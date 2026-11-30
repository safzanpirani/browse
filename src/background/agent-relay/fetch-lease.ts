// Fetch belongs to the socket that enabled it, not to the longer-lived debugger attachment.
import { type JsonObject } from "../../agent-relay/protocol"
import { TIMED_OUT, withTimeout } from "./wire"

const CDP_ACTIONS = { "Fetch.continueRequest": true, "Fetch.continueResponse": true, "Fetch.fulfillRequest": true,
  "Fetch.failRequest": true, "Fetch.getResponseBody": true }
type Lease = { owner: WebSocket; id: string; pending: number; closing: Promise<JsonObject> | undefined; stopped: boolean }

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
  onError: (tab: number, error: unknown) => void
  timeout?: number
}): FetchLeases {
  const held = new Map<number, Lease>()
  const limit = deps.timeout ?? 2_000

  function stop(tab: number, lease: Lease, reset = false): Promise<JsonObject> {
    lease.stopped = true
    return lease.closing ??= (async () => {
      let detached = false
      // CDP forbids disabling Fetch while a response body is being read. With a command still in flight, detach the
      // whole debugger so a late reply cannot resurrect the interception or act on a replacement lease.
      if (reset || lease.pending > 0 || await withTimeout(deps.cdp(tab, "Fetch.disable").catch(() => TIMED_OUT), limit) === TIMED_OUT) {
        if (await withTimeout(deps.detach(tab), limit) === TIMED_OUT) throw new Error("Could not confirm Fetch cleanup by detaching")
        detached = true
      }
      if (held.get(tab) === lease) held.delete(tab)
      return { detached }
    })().catch((error: unknown) => {
      // Keep the lease quarantined; neither a new route nor an attach can skip an unconfirmed detach.
      lease.closing = undefined
      throw error
    })
  }

  async function run(owner: WebSocket, tab: number, id: string, method: string, params?: JsonObject, reset = false): Promise<JsonObject> {
    let lease = held.get(tab)
    if (method === "Fetch.enable") {
      if (lease) throw new Error("Fetch is still active or stopping on this tab")
      lease = { owner, id, pending: 0, stopped: false, closing: undefined }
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
      if (lease.owner === socket) void stop(tab, lease).catch((error: unknown) => deps.onError(tab, error))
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
      if (!lease || (await stop(tab, lease, true)).detached !== true) await deps.detach(tab)
    },
    async beforeAttach(tab: number, socket: WebSocket) {
      const lease = held.get(tab)
      if (lease && (lease.stopped || lease.owner !== socket)) await stop(tab, lease)
    },
  }
}
