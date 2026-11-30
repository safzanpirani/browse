// Fetch belongs to the socket that enabled it, not to the longer-lived debugger attachment.
import { type JsonObject } from "../../agent-relay/protocol"
import { FETCH_CLEANUP_CLOSE, TIMED_OUT, sleep, withTimeout } from "./wire"

const CDP_ACTIONS = { "Fetch.continueRequest": true, "Fetch.continueResponse": true, "Fetch.fulfillRequest": true,
  "Fetch.failRequest": true, "Fetch.getResponseBody": true }
type Lease = { owner: WebSocket; id: string; pending: number; closing: Promise<JsonObject> | undefined;
  stopped: boolean; reset: boolean; disconnected: boolean }

export interface FetchLeases {
  run(owner: WebSocket, tab: number, id: string, method: string, params?: JsonObject, reset?: boolean): Promise<JsonObject>
  disconnect(socket: WebSocket): void
  beforeConnect(socket: WebSocket): Promise<void>
  detached(tab: number): void
  beforeAttach(tab: number, socket: WebSocket): Promise<void>
  detach(tab: number): Promise<void>
}

export function createFetchLeases(deps: {
  cdp: (tab: number, method: string, params?: JsonObject) => Promise<JsonObject>
  detach: (tab: number) => Promise<void>
  onDetached: (tab: number) => void
  onError: (tab: number, error: unknown) => void
  timeout?: number
}): FetchLeases {
  const held = new Map<number, Lease>()
  const limit = deps.timeout ?? 2_000

  function stop(tab: number, lease: Lease, reset = false): Promise<JsonObject> {
    lease.stopped = true
    lease.reset ||= reset || lease.pending > 0
    return lease.closing ??= (async () => {
      // CDP forbids disabling Fetch while a response body is being read. With a command still in flight, detach the
      // whole debugger so a late reply cannot resurrect the interception or act on a replacement lease.
      const disabled = !lease.reset && await withTimeout(deps.cdp(tab, "Fetch.disable").then(() => true, () => false), limit)
      // A rejected command can be retried. One whose result never arrived is ambiguous: only detach is safe.
      lease.reset ||= disabled === TIMED_OUT
      if (held.get(tab) !== lease) return { detached: true }
      const detached = lease.reset || disabled !== true
      if (detached && await withTimeout(deps.detach(tab), limit) === TIMED_OUT) {
        lease.reset = true
        throw new Error("Could not confirm Fetch cleanup by detaching")
      }
      if (held.get(tab) === lease) {
        if (detached) deps.onDetached(tab)
        held.delete(tab)
      }
      return { detached }
    })().catch((error: unknown) => {
      if (held.get(tab) !== lease) return { detached: true }
      // Keep the lease quarantined; neither a new route nor an attach can skip an unconfirmed detach.
      lease.closing = undefined
      // Force the same disconnect/recovery path even when Chrome failed teardown on a healthy relay connection.
      // A new socket cannot advertise inventory until Chrome confirms the old lease is gone.
      if (lease.owner.readyState === WebSocket.OPEN) lease.owner.close(FETCH_CLEANUP_CLOSE, "Fetch cleanup pending")
      throw error
    })
  }

  async function run(owner: WebSocket, tab: number, id: string, method: string, params?: JsonObject, reset = false): Promise<JsonObject> {
    let lease = held.get(tab)
    if (method === "Fetch.enable") {
      if (lease) throw new Error("Fetch is still active or stopping on this tab")
      lease = { owner, id, pending: 0, stopped: false, closing: undefined, reset: false, disconnected: false }
      held.set(tab, lease)
    } else if (!lease || lease.owner !== owner || lease.id !== id) {
      if (method === "Fetch.disable") return {} // Tab detached, or this activation never reached Chrome.
      throw new Error("Fetch lease is no longer active")
    }
    if (method === "Fetch.disable") return stop(tab, lease, reset)
    if (lease.stopped || (method !== "Fetch.enable" && !Object.hasOwn(CDP_ACTIONS, method))) throw new Error("Invalid Fetch lease command")
    lease.pending++
    try {
      return await deps.cdp(tab, method, params)
    } finally {
      lease.pending--
    }
  }

  function disconnect(socket: WebSocket) {
    for (const [tab, lease] of held) {
      if (lease.owner !== socket || lease.disconnected) continue
      lease.disconnected = true
      void retryDetachedSocket(tab, lease)
    }
  }

  async function retryDetachedSocket(tab: number, lease: Lease) {
    let backoff = 100
    while (held.get(tab) === lease) {
      try { await stop(tab, lease); return }
      catch (error) { deps.onError(tab, error) }
      await sleep(backoff)
      backoff = Math.min(backoff * 2, 5_000)
    }
  }

  return {
    run,
    disconnect,
    async beforeConnect(socket: WebSocket) {
      await Promise.all(Array.from(held, ([tab, lease]) => lease.owner !== socket ? stop(tab, lease) : undefined))
    },
    detached(tab: number) { held.delete(tab) },
    async detach(tab: number) {
      const lease = held.get(tab)
      if (lease && (await stop(tab, lease, true)).detached === true) return
      await deps.detach(tab)
      deps.onDetached(tab)
    },
    async beforeAttach(tab: number, socket: WebSocket) {
      const lease = held.get(tab)
      if (lease && (lease.stopped || lease.owner !== socket)) await stop(tab, lease)
    },
  }
}
