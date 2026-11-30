import { expect, test } from "bun:test"
import { createFetchLeases } from "../src/background/agent-relay/fetch-lease"
import { type JsonObject } from "../src/agent-relay/protocol"
import { FETCH_CLEANUP_CLOSE } from "../src/background/agent-relay/wire"

function gate<T>() {
  const { promise: done, resolve: release } = Promise.withResolvers<T>()
  return { done, release }
}

const socket = () => Object.create(null) as WebSocket

test("a lost socket clears only its tab's pending Fetch before permitting reuse", async () => {
  const first = socket(), second = socket()
  const paused = new Set([1, 2])
  const disabled = gate<void>()
  const leases = createFetchLeases({
    cdp: async (tab, method) => {
      if (method === "Fetch.disable") {
        await disabled.done
        paused.delete(tab)
      }
      return {}
    },
    detach: async () => { throw Error("unexpected detach") },
    onDetached: () => { throw Error("unexpected detach") },
    onError: (_, error) => { throw error },
  })
  await leases.run(first, 1, "first", "Fetch.enable")
  await leases.run(second, 2, "second", "Fetch.enable")
  leases.disconnect(first)
  await expect(leases.run(second, 1, "new", "Fetch.enable")).rejects.toThrow("stopping")
  const ready = leases.beforeAttach(1, second)
  expect(paused).toEqual(new Set([1, 2]))
  disabled.release(undefined)
  await ready
  expect(paused).toEqual(new Set([2]))
  await leases.run(second, 1, "new", "Fetch.enable")
  await leases.run(first, 1, "first", "Fetch.disable")
  // A stale disable from the dead socket did not affect the new activation.
  expect(await leases.run(second, 1, "new", "Fetch.continueRequest")).toEqual({})
})

test("socket loss during a body read waits for detach, never Fetch.disable", async () => {
  const owner = socket(), next = socket()
  const body = gate<JsonObject>(), detached = gate<void>()
  const commands: string[] = []
  const attached = new Set([7])
  let paused = true
  const leases = createFetchLeases({
    cdp: async (_, method) => {
      commands.push(method)
      return method === "Fetch.getResponseBody" ? body.done : {}
    },
    detach: async () => { commands.push("detach"); await detached.done; paused = false },
    onDetached: tab => { attached.delete(tab) },
    onError: (_, error) => { throw error },
  })
  await leases.run(owner, 7, "old", "Fetch.enable")
  const reading = leases.run(owner, 7, "old", "Fetch.getResponseBody")
  leases.disconnect(owner)
  await expect(leases.run(next, 7, "next", "Fetch.enable")).rejects.toThrow("stopping")
  expect(paused).toBe(true)
  const ready = leases.beforeConnect(next)
  detached.release(undefined)
  await ready
  expect(paused).toBe(false)
  expect(attached.has(7)).toBe(false) // Reconnect must not announce the explicitly detached debugger.
  await leases.beforeAttach(7, next)
  attached.add(7) // The relay must explicitly attach this same tab again.
  await leases.run(next, 7, "next", "Fetch.enable")
  body.release({body: "late"})
  await reading
  expect(commands).toEqual(["Fetch.enable", "Fetch.getResponseBody", "detach", "Fetch.enable"])
})

test("failed script cleanup closes a healthy socket and keeps its lease until Chrome confirms detach", async () => {
  const recovered = gate<void>()
  const closed: Array<[number, string]> = []
  let readyState: number = WebSocket.OPEN, detachAttempts = 0, paused = true
  const owner = {
    get readyState() { return readyState },
    close(code: number, reason: string) {
      closed.push([code, reason])
      readyState = WebSocket.CLOSING
      queueMicrotask(() => {
        readyState = WebSocket.CLOSED
        leases.disconnect(owner)
      })
    },
  } as WebSocket
  const leases = createFetchLeases({
    cdp: async (_, method) => {
      if (method === "Fetch.disable") throw Error("disable rejected")
      return {}
    },
    detach: async () => {
      if (++detachAttempts <= 2) throw Error("detach rejected")
      paused = false
    },
    onDetached: () => recovered.release(undefined),
    onError: (_, error) => { expect(String(error)).toContain("detach rejected") },
  })
  await leases.run(owner, 8, "old", "Fetch.enable")
  await expect(leases.run(owner, 8, "old", "Fetch.disable")).rejects.toThrow("detach rejected")
  expect(closed).toEqual([[FETCH_CLEANUP_CLOSE, "Fetch cleanup pending"]])
  const reconnected = socket()
  await expect(leases.run(reconnected, 8, "new", "Fetch.enable")).rejects.toThrow("stopping")
  expect(paused).toBe(true)
  await recovered.done
  expect(paused).toBe(false)
  expect(detachAttempts).toBe(3)
  await leases.beforeConnect(reconnected)
  await leases.run(reconnected, 8, "new", "Fetch.enable")
})

test("a disconnected lease retries failed disable and detach without a reconnect", async () => {
  const owner = socket(), recovered = gate<void>(), reported = gate<void>()
  let detachAttempts = 0, disableAttempts = 0, paused = true
  const leases = createFetchLeases({
    cdp: async (_, method) => {
      if (method === "Fetch.disable") { disableAttempts++; throw Error("disable rejected") }
      return {}
    },
    detach: async () => {
      detachAttempts++
      if (detachAttempts < 3) throw Error("transient detach failure")
      paused = false
    },
    onDetached: () => recovered.release(undefined),
    onError: (_, error) => { expect(String(error)).toContain("transient detach failure"); reported.release(undefined) },
  })
  await leases.run(owner, 9, "old", "Fetch.enable")
  leases.disconnect(owner)
  await reported.done
  expect(paused).toBe(true)
  await expect(leases.run(socket(), 9, "new", "Fetch.enable")).rejects.toThrow("stopping")
  await recovered.done
  expect([paused, disableAttempts, detachAttempts]).toEqual([false, 3, 3])
  await leases.run(socket(), 9, "new", "Fetch.enable")
})

test("a definitively rejected disable is retried if detach keeps failing", async () => {
  const owner = socket(), recovered = gate<void>()
  let disableAttempts = 0, detachAttempts = 0
  const leases = createFetchLeases({
    cdp: async (_, method) => {
      if (method === "Fetch.disable") {
        if (++disableAttempts === 1) throw Error("disable rejected")
        recovered.release(undefined)
      }
      return {}
    },
    detach: async () => { detachAttempts++; throw Error("detach rejected") },
    onDetached: () => { throw Error("unexpected detach") },
    onError: () => {},
  })
  await leases.run(owner, 10, "old", "Fetch.enable")
  leases.disconnect(owner)
  await recovered.done
  await leases.beforeConnect(socket())
  expect([disableAttempts, detachAttempts]).toEqual([2, 1])
  await leases.run(socket(), 10, "new", "Fetch.enable")
})
