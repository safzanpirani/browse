// Browse's helpers for one frame. Evaluated with Runtime.evaluate in a Page.createIsolatedWorld context, so nothing
// here (globals, prototype patches, listeners) is visible to the page's own scripts. The Rust side substitutes the
// two placeholders below with js/naming.js and js/capture.js (generated from cli/src/snapshot).
(() => {
  const createNaming = __NAMING__
  const capture = __CAPTURE__
  // The DOM epoch for the snapshot settle: domQuiet counts mutations while it waits, then keeps counting (the tail)
  // until the next capture reads the epoch, so a change between the two shows as a different epoch.
  const dom = { epoch: 0, tail: null, timer: 0 }
  const domEpoch = () => {
    if (dom.tail) {
      if (dom.tail.takeRecords().length) dom.epoch++
      dom.tail.disconnect()
      dom.tail = null
      clearTimeout(dom.timer)
    }
    return dom.epoch
  }
  const armDomTail = () => {
    if (dom.tail) {
      if (dom.tail.takeRecords().length) dom.epoch++
      clearTimeout(dom.timer)
      dom.timer = setTimeout(domEpoch, 5000)
      return
    }
    if (typeof MutationObserver !== "function") return
    const observer = new MutationObserver(() => { dom.epoch++ })
    observer.observe(document, { childList: true, subtree: true, attributes: true, characterData: true })
    dom.tail = observer
    dom.timer = setTimeout(domEpoch, 5000)
  }
  const withEpoch = (epoch, result) => {
    if (result && typeof result === "object") {
      result.epoch = epoch
      // Keep observing mutations between a needsSettle capture and the follow-up domQuiet call so content rendered
      // in that gap is never missed by the epoch check.
      if (result.needsSettle) armDomTail()
    }
    return result
  }
  const quoted = (value) => {
    const short = value.length > 80 ? `${value.slice(0, 80)}...` : value
    return `"${short.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`
  }
  const hiddenFromAria = (element) => {
    if (element.closest("[aria-hidden='true']")) return true
    const visible = element.checkVisibility?.({ visibilityProperty: true })
    if (visible !== undefined) return !visible
    const style = getComputedStyle(element)
    return style.display === "none" || style.visibility === "hidden"
  }
  // Input types a click activates (submits, toggles or opens a picker): never clicked just to focus them.
  const clickActivatedInputTypes = new Set(["button", "submit", "reset", "image", "checkbox", "radio", "file", "color", "range"])
  // Input types filled via keyboard input (matches injected-script.js kInputTypesToTypeInto, excluding "number"
  // which reports its own kind so synthetic-value drivers keep atomic insertText).
  const textInputTypes = new Set(["", "email", "password", "search", "tel", "text", "url"])
  // Deepest focused element, through shadow roots.
  const focused = () => {
    let active = document.activeElement
    while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement
    return active
  }
  // The box after `box` in a code split over one-letter boxes, in its form or else the closest element holding several.
  const nextCodeBox = (box) => {
    const isBox = (e) => e instanceof HTMLInputElement && e.type !== "hidden" && (e.maxLength === 1 || /\bone-time-code\b/.test(e.autocomplete))
    if (!isBox(box)) return null
    for (let group = box.form ?? box.parentElement; group; group = group.parentElement) {
      const boxes = Array.from(group.querySelectorAll("input")).filter(isBox)
      if (box.form || boxes.length > 1) return boxes.includes(box) ? boxes[boxes.indexOf(box) + 1] ?? null : null
    }
    return null
  }
  // Whether `now` still has every word of `before`, in order: the page only added to it.
  const onlyGrew = (before, now) => {
    const words = now.split(/\s+/)
    let at = 0
    return before.split(/\s+/).filter(Boolean).every((word) => (at = words.indexOf(word, at) + 1) > 0)
  }
  const nextFrame = (timeout = 120) => new Promise((resolve) => {
    // A hidden tab may never run animation frames; a timer keeps the check from hanging.
    let frame
    const timer = setTimeout(() => {
      globalThis.cancelAnimationFrame?.(frame)
      resolve(false)
    }, timeout)
    frame = requestAnimationFrame(() => { clearTimeout(timer); resolve(true) })
  })
  // Unthrottled macrotask turn for hidden tabs (where Chrome pauses rAF and clamps setTimeout to ~1 Hz).
  const nextTask = () => typeof MessageChannel === "function"
    ? new Promise((resolve) => { const ch = new MessageChannel(); ch.port1.onmessage = () => resolve(); ch.port2.postMessage(null) })
    : Promise.resolve()
  // The text a selector value asks for: a quoted string, /regex/flags (its literal characters), or bare text.
  const selectorText = (value) => {
    const raw = value.trim()
    const quote = raw[0]
    if (quote === '"' || quote === "'" || quote === "`") {
      const end = raw.lastIndexOf(quote)
      const inner = end > 0 ? raw.slice(1, end) : raw.slice(1)
      return inner.replace(/\\(.)/g, "$1")
    }
    if (raw[0] === "/" && raw.lastIndexOf("/") > 0) {
      return raw.slice(1, raw.lastIndexOf("/")).replace(/\\([sSdDwWbB])/g, " ").replace(/\\(.)/g, "$1").replace(/[\^$.*+?()[\]{}|]/g, " ")
    }
    return raw
  }
  // The role and name (or text) a selector part asks for, or null when it asks for neither.
  const nearMissTarget = (engine, body) => {
    if (engine === "internal:role" || engine === "role") {
      const role = /^\s*([a-zA-Z-]+)/.exec(body)?.[1]
      if (!role) return null
      const name = /\[\s*name\s*=\s*((?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|\/(?:[^/\\]|\\.)*\/)[a-z]*|[^\]]*)\s*\]/.exec(body)?.[1]
      return { role: role.toLowerCase(), name: name == null ? null : selectorText(name.replace(/^(["'])(.*)\1[a-z]*$/s, "$1$2$1")) }
    }
    if (engine === "internal:text" || engine === "text" || engine === "internal:label" || engine === "label") {
      return { role: null, name: selectorText(body.replace(/^(["'])(.*)\1[a-z]*$/s, "$1$2$1")) }
    }
    if (engine === "internal:attr") {
      const match = /^\s*\[\s*(placeholder|alt|title|aria-label)\s*=\s*(.*?)\s*\]\s*$/s.exec(body)
      return match ? { role: null, name: selectorText(match[2].replace(/^(["'])(.*)\1[a-z]*$/s, "$1$2$1")) } : null
    }
    return null
  }
  // The roles whose names selectors usually target; naming.roleFor falls back to the tag name for everything else.
  const nearMissRoles = new Set(["button", "checkbox", "combobox", "dialog", "heading", "img", "link", "listbox", "menuitem", "menuitemcheckbox", "menuitemradio", "option", "radio", "searchbox", "slider", "spinbutton", "summary", "switch", "tab", "textbox", "treeitem"])
  const textKey = (text) => text.toLowerCase().replace(/\s+/g, " ").trim()
  // Edit distance from want to the closest stretch of have, plus a little for the rest of have, so "Mensajes" is
  // closest to "Mensaje" and still close to "Mensaje para Ana".
  const nameDistance = (want, full) => {
    const have = full.slice(0, 300)
    if (!want) return have.length / 100
    let previous = new Array(have.length + 1).fill(0)
    for (let i = 1; i <= want.length; i++) {
      const current = [i]
      for (let j = 1; j <= have.length; j++) {
        current[j] = Math.min(previous[j] + 1, current[j - 1] + 1, previous[j - 1] + (want[i - 1] === have[j - 1] ? 0 : 1))
      }
      previous = current
    }
    return Math.min(...previous) + Math.abs(have.length - want.length) / 100
  }
  // How much of the element shows in the top-level viewport, or null when the observer doesn't answer in time.
  const viewportRatio = (element) => new Promise((resolve) => {
    const observer = new IntersectionObserver((entries) => {
      observer.disconnect()
      resolve(entries[0].intersectionRatio)
    })
    observer.observe(element)
    setTimeout(() => {
      observer.disconnect()
      resolve(null)
    }, 120)
  })
  const CLIP_OVERFLOW = /^(auto|scroll|hidden|clip)$/
  // Synchronous full-visibility check for when IntersectionObserver doesn't answer (background tabs, busy pages).
  const isFullyVisibleInViewport = (element) => {
    if (window !== window.top) return false
    const vw = document.documentElement.clientWidth || innerWidth
    const vh = document.documentElement.clientHeight || innerHeight
    const rect = element.getBoundingClientRect()
    if (rect.width <= 0 && rect.height <= 0) return false
    if (rect.top < -0.5 || rect.left < -0.5 || rect.bottom > vh + 0.5 || rect.right > vw + 0.5) return false
    const rootClipsBody = getComputedStyle(document.documentElement).overflowY !== "visible"
    let cur = element
    while (cur) {
      if (getComputedStyle(cur).position === "fixed") break
      const root = cur.getRootNode?.()
      const parent = cur.parentElement || (root && root.nodeType === 11 ? root.host : null)
      if (!parent || parent === document.documentElement) break
      if (parent !== document.body || rootClipsBody) {
        const style = getComputedStyle(parent)
        const clipX = CLIP_OVERFLOW.test(style.overflowX) || CLIP_OVERFLOW.test(style.overflow)
        const clipY = CLIP_OVERFLOW.test(style.overflowY) || CLIP_OVERFLOW.test(style.overflow)
        if (clipX || clipY) {
          const cr = parent.getBoundingClientRect()
          if (clipX) {
            const left = cr.left + parent.clientLeft
            const right = left + parent.clientWidth
            if (rect.left < left - 0.5 || rect.right > right + 0.5) return false
          }
          if (clipY) {
            const top = cr.top + parent.clientTop
            const bottom = top + parent.clientHeight
            if (rect.top < top - 0.5 || rect.bottom > bottom + 0.5) return false
          }
        }
      }
      cur = parent
    }
    return true
  }
  const rectOf = (element) => {
    const r = element.getBoundingClientRect()
    return { x: r.left, y: r.top, width: r.width, height: r.height }
  }
  // What a ref means: one node, with the item around it. A list drawn by index keeps its nodes and writes the next item
  // into them, and a detail pane keeps its one Delete button while another record loads, so the node alone doesn't say
  // which item a control acts on. A ref is refused once anything recorded here changed (`changed`).
  const TEXT_MAX = 5000
  const SKIP_TEXT = new Set(["script", "style", "noscript", "template", "textarea"])
  // Unknown action names include translations and icons. Only known passive controls get the relaxed check.
  const ACTIONS = new Set(["button", "link", "menuitem", "menuitemcheckbox", "menuitemradio"])
  const PASSIVE = /^(?:open|view|print|show|hide|expand|collapse)$/iu
  const GRAVE = /\b(?:delete|remove|discard|erase|destroy|trash|archive|clear|reset|revoke|cancel|end|stop|terminate|kill|unsubscribe|unfollow|unlink|disconnect|leave|block|ban|kick|report|send|submit|post|publish|reply|forward|share|invite|call|pay|buy|order|checkout|check out|purchase|subscribe|donate|transfer|withdraw|refund|confirm|approve|accept|agree|decline|reject|merge|deploy|sign|yes|ok|okay)\b|[✕✖✗×🗑]/iu
  const ITEMS = "dialog, [role=dialog], [role=alertdialog], form, tr, [role=row], li, [role=listitem], article, [role=article], section, aside, main, [role=main]"
  const HEADINGS = "h1, h2, h3, h4, h5, h6, [role=heading]"
  const parentOf = (element) => element.parentElement ?? element.getRootNode().host ?? null
  const holds = (outer, element) => {
    for (let at = element; at; at = parentOf(at)) if (at === outer) return true
    return false
  }
  // Rows share their ancestors, so what is read of an element is kept for as long as one look at the page takes
  // (`atOnce`: no page code runs in between).
  let look = null
  const atOnce = (work) => {
    if (look) return work()
    look = new Map()
    try {
      return work()
    } finally {
      look = null
    }
  }
  const once = (read) => (element) => {
    if (!look) return read(element)
    if (!look.has(read)) look.set(read, new Map())
    const known = look.get(read)
    if (!known.has(element)) known.set(element, read(element))
    return known.get(element)
  }
  // An element's own text, open shadow roots included and what the user types left out; cut after TEXT_MAX.
  const itemText = once((element) => {
    let text = ""
    const walk = (node) => {
      if (text.length > TEXT_MAX) return
      if (node.nodeType === 3) text += node.data + " "
      else if (node.nodeType === 11 || (node.nodeType === 1 && !SKIP_TEXT.has(node.localName) && !node.isContentEditable)) {
        if (node.shadowRoot) walk(node.shadowRoot)
        for (const child of node.childNodes) walk(child)
      }
    }
    walk(element)
    return text.replace(/\s+/g, " ").trim()
  })
  // Ages, durations and percentages tick without the item changing; amounts, dates and clock times don't.
  const steady = (text) => text.replace(/\b\d+(?:\.\d+)?\s?(?:%|(?:ms|s|secs?|seconds?|m|mins?|minutes?|h|hrs?|hours?|d|days?)\b)/g, "#")
  const places = once((parent) => new Map(Array.from(parent.children, (child, index) => [child, index])))
  const placeOf = (element) => (element.parentNode ? places(element.parentNode).get(element) : -1)
  const marksOf = once((row) => Array.from(row.querySelectorAll("[href], [src], [id]")).slice(0, 12).map((n) => n.getAttribute("href") || n.getAttribute("src") || n.id).join("\n"))
  const headingOf = once((row) => {
    for (let at = row; at; at = parentOf(at)) {
      const found = at.querySelectorAll(HEADINGS)
      if (found.length > 0) return Array.from(found).slice(0, 5).map(itemText).join("\n")
    }
    return ""
  })
  // For each lookalike, the highest ancestor that holds it and no other: its row. Lookalikes that share their parent
  // get that parent.
  const rowsOf = (elements) => {
    const counts = new Map()
    for (const element of elements) {
      for (let at = parentOf(element); at && at !== document.body; at = parentOf(at)) counts.set(at, (counts.get(at) ?? 0) + 1)
    }
    return elements.map((element) => {
      let row = null
      for (let at = parentOf(element); at && at !== document.body && counts.get(at) === 1; at = parentOf(at)) {
        if (row && itemText(at).length > TEXT_MAX) break
        row = at
      }
      return row ?? parentOf(element)
    })
  }
  // The item a single control acts on: the closest container that says more than the control does.
  const itemOf = (element) => {
    const own = itemText(element)
    let row = null
    for (let at = parentOf(element); at && at !== document.body; at = parentOf(at)) {
      const text = itemText(at)
      if (row && text.length > TEXT_MAX) break
      row = at
      if (at.matches(ITEMS) && text !== own) break
    }
    return row ?? parentOf(element)
  }
  const around = (target, element, row) => ({
    text: target.headingOnly ? "" : itemText(row),
    place: target.twin ? placeOf(row) : 0,
    spot: target.exact && !target.headingOnly ? placeOf(element) : 0,
    marks: target.twin ? marksOf(row) : "",
    heading: target.exact && !target.twin ? headingOf(row) : "",
  })

  // What each element of a snapshot is recorded as, by its key: [{ key, role, name, element }].
  const targetsOf = (seen, truncated) => {
    const targets = new Map()
    for (const group of Map.groupBy(seen, (item) => `${item.role}\n${item.name ?? ""}`).values()) {
      const twin = group.length > 1
      const { role, name } = group[0]
      const knownRisk = name ? GRAVE.test(name) : ACTIONS.has(role)
      const exact = knownRisk || (ACTIONS.has(role) && (!PASSIVE.test(name) || group.some(({ element }) => element.closest("dialog, [role=dialog], [role=alertdialog]"))))
      const rows = twin ? rowsOf(group.map((item) => item.element)) : [exact || truncated ? itemOf(group[0].element) : group[0].element.closest("tr, [role=row], li, [role=listitem]")]
      const made = group.map((item, index) => {
        const target = { element: new WeakRef(item.element), twin, exact, exactText: exact, row: rows[index] && new WeakRef(rows[index]) }
        // A general status message elsewhere in the page isn't an item's text. Keep its heading, though.
        target.headingOnly = exact && !knownRisk && !twin && rows[index]?.matches("body, main, [role=main]")
        if (rows[index]) Object.assign(target, around(target, item.element, rows[index]))
        targets.set(item.key, target)
        return target
      })
      if (!twin || exact) continue
      // Rows that differ only in what ticks ("3 min ago") are told apart by exactly that.
      const counts = new Map()
      for (const { text } of made) counts.set(steady(text), (counts.get(steady(text)) ?? 0) + 1)
      for (const target of made) target.exactText = counts.get(steady(target.text)) > 1
    }
    return targets
  }

  return {
    inj: undefined,

    // Compact snapshot capture (today's snapshot()).
    capture(settings) {
      return this.captured(settings, undefined)
    },
    captureWithin(element, settings) {
      return this.captured(settings, element)
    },
    // A within root given as a snapshot ref, resolved as actions resolve it (selector chains through shadow roots
    // included). { refStatus } when it doesn't resolve to one element.
    captureRef(id, settings) {
      const found = this.refResolve(id)
      if (typeof found === "string") return { refStatus: found }
      return this.captured(settings, found)
    },
    // A within root given as a Playwright selector: the only match, else the first visible one with a note, as the
    // CSS path in capture does. null when nothing matches.
    captureSelector(selector, settings) {
      const matches = this.queryAll(selector)
      if (matches.length === 0) return null
      const visible = (element) => element.checkVisibility?.({ visibilityProperty: true }) ?? true
      const root = matches.length === 1 ? matches[0] : (matches.find(visible) ?? matches[0])
      const result = this.captured(settings, root)
      if (matches.length > 1) {
        const which = visible(root) ? "the first visible one" : "the first (none is visible)"
        result.notes = [`within "${selector}" matched ${matches.length} elements; showing ${which}`, ...(result.notes || [])]
      }
      return result
    },

    // Runs a capture and keeps, for the refs it may get, the very nodes it saw with the item around each: looking them up
    // again when the refs are handed out could find another row. `currentRefs` names the refs that still mean their node.
    captured(settings, root) {
      if (settings.allowedUrl != null && location.href !== settings.allowedUrl) throw Error("The tab left the allowed page before capture")
      if (!this.refs || this.registry !== settings.registry) {
        // Another relay's numbers: the ones it gives out again mean other elements.
        this.registry = settings.registry
        this.refs = new Map()
        this.refIds = new WeakMap()
        this.captures = new Map()
      }
      const seen = []
      const own = { ...settings, seen }
      const result = withEpoch(domEpoch(), root ? capture(root, own) : capture(own))
      const naming = createNaming()
      const targets = atOnce(() => {
        result.currentRefs = {}
        for (const { key, element } of seen) {
          const id = this.refIds.get(element)
          if (id && this.refs.has(id) && this.changed(this.refs.get(id), naming) === null) result.currentRefs[key] = id
        }
        return targetsOf(seen, result.truncated)
      })
      this.captureId = (this.captureId ?? 0) + 1
      this.captures.set(this.captureId, targets)
      this.captures.delete(this.captureId - 6)
      result.capture = this.captureId
      return result
    },

    // Selectors (Playwright syntax through the injected script).
    queryAll(selector, root) {
      const inj = this.inj
      return inj.querySelectorAll(inj.parseSelector(selector), root || document)
    },
    // The element, "none", or "multiple:<count>:<preview>|<preview>".
    query(selector, strict, root) {
      const matches = this.queryAll(selector, root)
      if (matches.length === 0) return "none"
      if (strict && matches.length > 1) {
        const previews = matches.slice(0, 4).map((element) => this.inj.previewNode(element))
        return `multiple:${matches.length}:${previews.join("\n")}`
      }
      return matches[0]
    },
    count(selector) {
      return this.queryAll(selector).length
    },
    // What the page has instead, for a selector that matched nothing: { role, items: [{ role, name, ref }] } with up
    // to 5 elements of the selector's role (closest name first), or with the selector's name or text on other roles
    // when the role has none. ref is the last snapshot's ref for the element, if it had one. null when the selector
    // names no role or text to compare (CSS, xpath, test ids).
    nearMisses(selector) {
      const parts = this.inj.parseSelector(selector).parts
      const last = parts[parts.length - 1]
      if (!last || typeof last.body !== "string") return null
      const target = nearMissTarget(last.name, last.body)
      if (!target) return null
      const naming = createNaming()
      const refs = { get: (element) => {
        const id = this.refIds?.get(element)
        return id && this.refs.has(id) && this.changed(this.refs.get(id), naming) === null ? id : null
      } }
      const describe = (element, role, distance) => ({ role, name: naming.identityNameFor(element, role) || "", ref: refs.get(element) ?? null, distance })
      const want = target.name == null ? null : textKey(target.name)
      const rank = (list) => list
        .sort((a, b) => a.distance - b.distance)
        .slice(0, 5)
        .map(({ role, name, ref }) => ({ role, name, ref }))
      if (target.role) {
        let sameRole = []
        try {
          sameRole = this.queryAll(`internal:role=${target.role}`)
        } catch {}
        if (sameRole.length > 0) {
          return {
            role: target.role,
            items: rank(sameRole.slice(0, 500).map((element) => {
              const item = describe(element, target.role, 0)
              item.distance = want == null ? 0 : nameDistance(want, textKey(item.name))
              return item
            })),
          }
        }
      }
      if (!want) return { role: target.role, items: [] }
      // Elements of any role whose name is close to the one the selector asked for.
      const close = []
      const all = this.queryAll("*")
      for (let index = 0; index < all.length && index < 5000; index++) {
        const element = all[index]
        const role = naming.roleFor(element)
        if (!nearMissRoles.has(role) || hiddenFromAria(element)) continue
        const name = naming.identityNameFor(element, role) || ""
        if (!name) continue
        const distance = nameDistance(want, textKey(name))
        if (distance <= Math.max(1, Math.floor(want.length / 3))) close.push({ role, name, ref: refs.get(element) ?? null, distance })
      }
      return { role: target.role, items: rank(close) }
    },

    // Binds the refs of a capture to the nodes it saw. A ref is given once: it never moves to another node, and one whose
    // item changed gets a successor with a new number, so an old one in anybody's hands is refused. With merge (a
    // snapshot that shows part of the page) the refs it didn't show stay.
    rememberRefs(refs, merge) {
      const before = this.refs ?? new Map()
      if (!merge) this.refs = new Map()
      for (const { id, capture, selector, role, name } of refs) {
        const target = this.captures?.get(capture)?.get(selector)
        const element = target?.element.deref()
        if (!element) continue
        const known = this.refIds.get(element) === id ? before.get(id) : undefined
        this.refs.set(id, known ?? { ...target, role, name: role == null ? null : name ?? "", own: role == null ? steady(itemText(element)) : "" })
        this.refIds.set(element, id)
      }
      return this.refs.size
    },
    // How a ref's target differs from what the ref was given for; null when it is the same. `after` holds what the
    // agent's own press just did to the item (a label that reads "Deleting…"). While `typing`, a hint the page adds
    // beside the field ("Too short") is no other item.
    changed(target, naming, after, typing) {
      const element = target.element.deref()
      if (!element?.isConnected) return "is gone; the page removed or re-rendered it"
      if (target.role != null) {
        const role = naming.roleFor(element)
        const name = naming.identityNameFor(element, role) || ""
        if (role !== target.role) return `is now ${role} ${quoted(name)}`
        if (name !== target.name && name !== after?.name) return `now reads ${quoted(name)}`
      } else if (steady(itemText(element)) !== target.own && !after) return "reads differently now"
      if (!target.row) return null
      const row = target.row.deref()
      if (!row?.isConnected || !holds(row, element)) return "is still on the page, but it left its row"
      const now = around(target, element, row)
      const same = (key) => now[key] === target[key] || now[key] === after?.[key]
      const hint = typing && !target.exactText && onlyGrew(steady(target.text), steady(now.text))
      if (!same("text") && !hint && (target.exactText || steady(now.text) !== steady(target.text))) return "is still on the page, but the text around it changed, so it may belong to another item now"
      if (!same("heading") || !same("marks")) return "is still on the page, but the page around it shows another item now"
      if (!same("place") || !same("spot")) return "is still on the page, but its place among its neighbours changed"
      return null
    },
    // The node of a ref, "hidden", or "none" when it isn't the one the ref was given for.
    refResolve(id) {
      const target = this.refs?.get(id)
      if (!target || this.changed(target, createNaming()) !== null) return "none"
      const element = target.element.deref()
      return target.role != null && hiddenFromAria(element) ? "hidden" : element
    },
    refStale(id, role, name) {
      const target = this.refs?.get(id)
      const change = target ? this.changed(target, createNaming()) : "is gone; the page removed or re-rendered it"
      return `ref ${id} is stale: ${role} ${quoted(name ?? "")} ${change ?? "changed while browse looked at it"}; call snapshot again`
    },
    // The page can change between the last look and the press, so the page's own thread checks the refs once more as the
    // press arrives, before any handler of the page sees it, and stops a press that would act on another item.
    // Returns why a ref can't be pressed, or null. `once`: only the first press counts (a drag moves its own row).
    refArm(ids, once) {
      const naming = createNaming()
      const targets = []
      for (const id of ids) {
        const target = id.startsWith("aria:") ? this.ariaTargets?.get(id.slice(5)) : this.refs?.get(id)
        const reason = target ? this.changed(target, naming) : "is gone"
        if (reason !== null) return reason
        // `after` belongs to this press only, never to a later press on the same ref.
        targets.push({ ...target })
      }
      this.refDisarm()
      const controller = new AbortController()
      const guard = (event) => this.guard(event)
      const timer = setTimeout(() => this.refDisarm(), 3000)
      this.armed = { targets, once, until: performance.now() + 3000, reason: null, pressed: false, controller, timer }
      for (const type of ["pointerdown", "mousedown", "pointerup", "mouseup", "click", "auxclick", "keydown", "beforeinput"]) {
        window.addEventListener(type, guard, { capture: true, signal: controller.signal })
      }
      return null
    },
    // Check the original row, not what a previous click or key left behind. A long typing run keeps its guard alive.
    checkField(element) {
      const armed = this.armed
      if (!armed) return
      const target = armed.targets.find((entry) => entry.element.deref() === element)
      if (!target) return
      armed.reason ??= this.changed(target, createNaming(), undefined, true)
      if (armed.reason !== null) throw new Error(`The ref is stale: its element ${armed.reason}; check the field before retrying`)
      clearTimeout(armed.timer)
      armed.until = performance.now() + 3000
      armed.timer = setTimeout(() => this.refDisarm(), 3000)
    },
    // Where the keys sent to `element` go now: the field itself, or the box of its code the page passed the focus on to.
    keysAt(element) {
      const field = this.fieldOf(element)
      const active = focused()
      const at = this.passed?.field.deref() === field ? this.passed.at.deref() : field
      if (active === field) this.passed = null
      else if (at && active && active === at) return at
      else if (active && active === nextCodeBox(at)) {
        this.passed = { field: new WeakRef(field), at: new WeakRef(active) }
        return active
      }
      return field
    },
    // The field that keys to `element` are for. A label keeps the one it had at the last focus check before the typing.
    fieldOf(element) {
      if (!(element instanceof HTMLLabelElement && element.control)) return element
      return this.labelled?.label === element ? this.labelled.field : element.control
    },
    // Whether `next` is the field that the page put in the place of `old` after `typed` was typed there, ready for the
    // rest: the same kind, focused, holding what was typed (`whole`: only that) with the caret behind it. A field that
    // doesn't tell its caret (email, number) never is.
    takesOver(next, old, typed, whole, requireDocumentFocus) {
      const before = this.fieldOf(old)
      const field = next instanceof HTMLLabelElement && next.control ? next.control : next
      if (before.isConnected || !(field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement)) return false
      if (focused() !== field || (requireDocumentFocus && !document.hasFocus()) || field.readOnly) return false
      if (this.kind(field) !== this.kind(before) || field.type !== before.type) return false
      if (whole ? field.value !== typed : !(field.value.endsWith(typed) && field.value.startsWith(before.value))) return false
      this.labelled = next === field ? null : { label: next, field }
      this.caretToEnd(field)
      return field.selectionStart === field.value.length && field.selectionEnd === field.value.length
    },
    refDisarm() {
      if (!this.armed) return null
      clearTimeout(this.armed.timer)
      this.armed.controller.abort()
      const reason = this.armed?.reason ?? null
      this.armed = null
      return reason
    },
    guard(event) {
      const armed = this.armed
      if (!armed || !event.isTrusted) return
      if (performance.now() > armed.until) {
        this.refDisarm()
        return
      }
      const key = event.type === "keydown" || event.type === "beforeinput"
      // A modifier for a pointer click goes to the old focus, not to the click target.
      if (key && ["Control", "Alt", "Shift", "Meta"].includes(event.key)) return
      if (armed.reason === null) {
        if (armed.pressed && armed.once) return
        // One input arrives as several events (pointerdown, mousedown); what the first one's handlers did is the page's answer.
        if (!key && event.timeStamp === armed.stamp) return
        const naming = createNaming()
        const path = event.composedPath()
        for (const target of armed.targets) {
          const element = target.element.deref()
          const inside = path.indexOf(key ? this.keysAt(element) : element)
          // A layout shift can put a differently named control here without changing the original at all.
          // Drag endpoints need not both be in the event path. A label can stand in for its control.
          if (!armed.once && inside < 0 && (event.type === "pointerdown" || key) &&
              !path.some((node) => node instanceof HTMLLabelElement && node.control === element)) {
            armed.reason = "moved, and the press missed it"
          }
          if (!key && target.role != null) {
            // Only what lies inside the target, or everything when the press misses it.
            const twin = (inside < 0 ? path : path.slice(0, inside)).find((n) => n.nodeType === 1 && naming.roleFor(n) === target.role && (naming.identityNameFor(n, target.role) || "") === (target.name ?? ""))
            if (twin && !armed.targets.some((t) => t.element.deref() === twin)) armed.reason = "moved, and another one like it is in its place"
          }
          // A later event of the press that doesn't concern the target (Enter in a field clicks the form's button).
          if (!key && armed.pressed && inside < 0) continue
          armed.reason ??= this.changed(target, naming, key ? undefined : target.after, key)
        }
      }
      if (armed.reason !== null) {
        event.preventDefault()
        event.stopImmediatePropagation()
        return
      }
      armed.pressed = true
      armed.stamp = event.timeStamp
      setTimeout(() => {
        for (const target of armed.targets) {
          const element = target.element.deref()
          const row = target.row?.deref()
          target.after = element && { name: target.role == null ? "" : createNaming().identityNameFor(element, target.role) || "", ...(row ? around(target, element, row) : {}) }
        }
      }, 0)
    },
    // The first element for a snapshot selector (CSS, or a `host >> inner` chain through shadow roots).
    first(selector) {
      if (selector.includes(" >> ")) return this.queryAll(selector)[0] ?? "none"
      return document.querySelector(selector) ?? "none"
    },
    // Aria snapshot (Playwright's AI mode) with editable values redacted, as cli/src/snapshot/aria-snapshot.ts does.
    ariaSnapshot(element, options) {
      const restore = this.redact()
      try {
        return this.inj.ariaSnapshotJSON(element || document.body || document.documentElement, { mode: "ai", ...options })
      } finally {
        restore()
        if (this.ariaInj !== this.inj) [this.ariaInj, this.ariaTargets] = [this.inj, new Map()]
        const naming = createNaming()
        const seen = Array.from(this.inj._lastAriaSnapshotForQuery?.info ?? [], ([key, { element }]) => {
          const role = naming.roleFor(element) || null
          return { key, role, name: role && (naming.identityNameFor(element, role) || ""), element }
        }).filter((item) => !this.ariaTargets.has(item.key))
        const targets = targetsOf(seen)
        for (const { key, role, name, element } of seen) this.ariaTargets.set(key, { ...targets.get(key), role, name, own: role == null ? steady(itemText(element)) : "" })
      }
    },
    renderAria(json) {
      return this.inj.__renderYaml(json)
    },
    // Playwright keeps a ref on its node while role and name stay, so what is around it is checked here, against the
    // first time the ref was given.
    ariaRef(ref) {
      const element = this.queryAll(`aria-ref=${ref}`)[0]
      const target = this.ariaTargets?.get(ref)
      return element && target?.element.deref() === element && this.changed(target, createNaming()) === null ? element : "none"
    },
    // How an iframe reads in an aria snapshot: its title (or aria-label, name, src host) and src host.
    iframeInfo(element) {
      const text = (value) => (value ?? "").trim()
      let src = ""
      const raw = element.getAttribute("src")
      if (raw) {
        try {
          const url = new URL(raw, document.baseURI)
          src = url.host || url.protocol.replace(/:$/, "")
        } catch {}
      }
      const name = text(element.getAttribute("title")) || text(element.getAttribute("aria-label")) || text(element.getAttribute("name"))
      return { name: name || src || "frame", src }
    },
    // The root for a within selector: the only match, else the first visible one. "none" when nothing matches.
    pickRoot(selector) {
      const matches = this.queryAll(selector)
      if (matches.length <= 1) return matches[0] ?? "none"
      return matches.find((element) => element.checkVisibility?.({ visibilityProperty: true }) ?? true) ?? matches[0]
    },
    redact() {
      // Patches this world's prototypes only: the page's world keeps its own.
      const nonTextInputTypes = new Set(["button", "checkbox", "file", "hidden", "image", "radio", "reset", "submit"])
      const editableNameAttributes = new Set(["alt", "aria-description", "aria-describedby", "aria-label", "aria-labelledby", "aria-placeholder", "placeholder", "title"])
      const valueAttributes = new Set(["aria-valuenow", "aria-valuetext", "value"])
      const valueRoles = new Set(["meter", "progressbar", "scrollbar", "separator", "slider", "spinbutton"])
      const readOnlyAutocompleteTokens = new Set(["current-password", "new-password", "one-time-code", "cc-number", "cc-csc", "cc-exp", "cc-exp-month", "cc-exp-year"])
      const saved = {
        inputValue: Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value"),
        textareaValue: Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value"),
        nodeValue: Object.getOwnPropertyDescriptor(Node.prototype, "nodeValue"),
        textContent: Object.getOwnPropertyDescriptor(Node.prototype, "textContent"),
        innerText: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "innerText"),
        getAttribute: Object.getOwnPropertyDescriptor(Element.prototype, "getAttribute"),
      }
      const getAttribute = (element, name) => saved.getAttribute.value.call(element, name)
      const explicitEditableState = (element) => {
        const value = getAttribute(element, "contenteditable")
        if (value === null) return undefined
        const normalized = value.trim().toLowerCase()
        if (normalized === "false") return false
        return normalized === "" || normalized === "true" || normalized === "plaintext-only" ? true : undefined
      }
      const composedParent = (node) => {
        if (node.parentNode) return node.parentNode
        const treeRoot = node.getRootNode?.()
        return treeRoot instanceof ShadowRoot ? treeRoot.host : null
      }
      const isInEditableSubtree = (node) => {
        let current = node.nodeType === Node.TEXT_NODE ? node.parentNode : node
        while (current) {
          if (current instanceof Element) {
            const explicit = explicitEditableState(current)
            if (explicit !== undefined) return explicit
            if (current instanceof HTMLElement && current.isContentEditable) return true
          }
          current = composedParent(current)
        }
        return false
      }
      const isEditableDescendant = (element) => explicitEditableState(element) !== true && isInEditableSubtree(element)
      const isNativeTextControl = (element) => element instanceof HTMLTextAreaElement
        || (element instanceof HTMLInputElement && !nonTextInputTypes.has(element.type))
      const isReadOnlyTextControl = (element) => {
        if (!isNativeTextControl(element) || !element.readOnly) return false
        if (element instanceof HTMLInputElement && element.type === "password") return false
        const autocomplete = getAttribute(element, "autocomplete")
        return autocomplete === null || !autocomplete.trim().toLowerCase().split(/\s+/).some((token) => readOnlyAutocompleteTokens.has(token))
      }
      const isValueRole = (element) => {
        const role = getAttribute(element, "role")
        return role !== null && role.trim().toLowerCase().split(/\s+/).some((candidate) => valueRoles.has(candidate))
      }
      const hasRedactedText = (node) => isInEditableSubtree(node)
        || (node.nodeType === Node.TEXT_NODE && node.parentElement && isNativeTextControl(node.parentElement))
      Object.defineProperty(HTMLInputElement.prototype, "value", {
        ...saved.inputValue,
        get() { return isNativeTextControl(this) && !isReadOnlyTextControl(this) ? "" : saved.inputValue.get.call(this) },
      })
      Object.defineProperty(HTMLTextAreaElement.prototype, "value", {
        ...saved.textareaValue,
        get() { return isReadOnlyTextControl(this) ? saved.textareaValue.get.call(this) : "" },
      })
      Object.defineProperty(Node.prototype, "nodeValue", {
        ...saved.nodeValue,
        get() { return this.nodeType === Node.TEXT_NODE && hasRedactedText(this) ? "" : saved.nodeValue.get.call(this) },
      })
      Object.defineProperty(Node.prototype, "textContent", {
        ...saved.textContent,
        get() { return (this instanceof Element && isNativeTextControl(this)) || hasRedactedText(this) ? "" : saved.textContent.get.call(this) },
      })
      Object.defineProperty(HTMLElement.prototype, "innerText", {
        ...saved.innerText,
        get() { return isNativeTextControl(this) || isInEditableSubtree(this) ? "" : saved.innerText.get.call(this) },
      })
      Object.defineProperty(Element.prototype, "getAttribute", {
        ...saved.getAttribute,
        value(name) {
          const attribute = String(name).toLowerCase()
          if (valueAttributes.has(attribute)
            && (isValueRole(this) || isInEditableSubtree(this)
              || (isNativeTextControl(this) && (attribute !== "value" || !isReadOnlyTextControl(this))))) return null
          if (editableNameAttributes.has(attribute) && isEditableDescendant(this)) return null
          return saved.getAttribute.value.call(this, name)
        },
      })
      return () => {
        Object.defineProperty(HTMLInputElement.prototype, "value", saved.inputValue)
        Object.defineProperty(HTMLTextAreaElement.prototype, "value", saved.textareaValue)
        Object.defineProperty(Node.prototype, "nodeValue", saved.nodeValue)
        Object.defineProperty(Node.prototype, "textContent", saved.textContent)
        Object.defineProperty(HTMLElement.prototype, "innerText", saved.innerText)
        Object.defineProperty(Element.prototype, "getAttribute", saved.getAttribute)
      }
    },

    // Element descriptions for results: `button "Save"`.
    describe(element) {
      const naming = createNaming()
      if (!(element instanceof Element)) return "node"
      const role = naming.roleFor(element)
      const name = naming.accessibleName(element)
      return name ? `${role} ${quoted(name)}` : role
    },
    kind(element) {
      if (element instanceof HTMLSelectElement) return element.multiple ? "select-multiple" : "select"
      if (element instanceof HTMLInputElement) {
        const type = element.type.toLowerCase()
        if (type === "checkbox" || type === "radio" || type === "file" || type === "number") return type
        return textInputTypes.has(type) ? "text-input" : "other"
      }
      if (element instanceof HTMLTextAreaElement) return "textarea"
      if (element instanceof HTMLElement && element.isContentEditable) return "contenteditable"
      const role = element.getAttribute?.("role")
      if (role === "checkbox" || role === "switch" || role === "radio" || role === "menuitemcheckbox" || role === "menuitemradio") return "checkbox"
      if (element instanceof HTMLLabelElement && element.control) return this.kind(element.control)
      return "other"
    },
    isFrameOwner(element) {
      return element instanceof HTMLIFrameElement || element instanceof HTMLFrameElement
    },
    // A selector for an <iframe> or <frame> in hints, checked to match only it the way browse's selectors read it: by
    // id, title or name, else its position among the page's frames of that kind. null when none can be trusted.
    frameSelector(element) {
      const tag = element.localName
      // A bare "frame" piece means "enter the frame" in a chain: never suggest one.
      const base = tag === "frame" ? "css=frame" : tag
      const only = (selector) => {
        try {
          const matches = this.queryAll(selector)
          return matches.length === 1 && matches[0] === element
        } catch {
          return false
        }
      }
      const candidates = []
      if (element.id && /^[A-Za-z_][\w-]*$/.test(element.id)) candidates.push(`${tag}#${element.id}`)
      for (const attribute of ["title", "name"]) {
        const value = element.getAttribute(attribute)
        if (value) candidates.push(`${tag}[${attribute}=${JSON.stringify(value)}]`)
      }
      let all = []
      try {
        all = this.queryAll(base)
      } catch {}
      const index = all.indexOf(element)
      if (index >= 0) candidates.push(all.length === 1 ? base : `${base} >> nth=${index}`)
      return candidates.find(only) ?? null
    },

    // Actionability. "ok", "notconnected", or the first missing state: "visible", "enabled", "editable", "stable".
    async checkStates(element, states) {
      if (!element.isConnected) return "notconnected"
      for (const state of states) {
        if (state === "stable") continue
        const result = this.inj.elementState(element, state)
        if (result.received === "error:notconnected") return "notconnected"
        if (!result.matches) return state
      }
      if (states.includes("stable")) {
        const target = this.inj.retarget(element, "no-follow-label")
        if (!target) return "notconnected"
        let last = rectOf(target)
        if (document.visibilityState === "visible") {
          for (let count = 0; count < 2; count++) {
            await nextFrame()
            if (!target.isConnected) return "notconnected"
            const now = rectOf(target)
            if (now.x !== last.x || now.y !== last.y || now.width !== last.width || now.height !== last.height) return "stable"
            last = now
          }
        } else {
          // Chrome pauses rAF and clamps setTimeout to ~1 Hz on hidden tabs; yield one unthrottled task instead.
          await nextTask()
          if (!target.isConnected) return "notconnected"
          const now = rectOf(target)
          if (now.x !== last.x || now.y !== last.y || now.width !== last.width || now.height !== last.height) return "stable"
        }
      }
      return "ok"
    },
    // Centers the element unless it is already fully in view (clipping scroll containers and iframes included).
    async scrollIntoView(element) {
      if (document.visibilityState === "visible") {
        const ratio = await viewportRatio(element)
        // A busy page can miss the observer's deadline: that says nothing about the element, so its boxes decide.
        if (ratio === 1 || (ratio === null && isFullyVisibleInViewport(element))) return
      } else if (isFullyVisibleInViewport(element)) {
        return
      }
      element.scrollIntoView({ block: "center", inline: "center", behavior: "instant" })
    },
    // A point inside the element in this frame's viewport coordinates, or null when it has no box in the viewport.
    clickPoint(element, position) {
      const rects = Array.from(element.getClientRects()).filter((rect) => rect.width > 0 && rect.height > 0)
      const viewport = { width: document.documentElement.clientWidth || innerWidth, height: document.documentElement.clientHeight || innerHeight }
      if (rects.length === 0) return null
      if (position) {
        const box = element.getBoundingClientRect()
        return { x: box.left + position.x, y: box.top + position.y, inViewport: true, viewport }
      }
      for (const rect of rects) {
        const left = Math.max(rect.left, 0)
        const top = Math.max(rect.top, 0)
        const right = Math.min(rect.right, viewport.width)
        const bottom = Math.min(rect.bottom, viewport.height)
        if (right - left >= 1 && bottom - top >= 1) {
          return { x: (left + right) / 2, y: (top + bottom) / 2, width: right - left, height: bottom - top, inViewport: true, viewport }
        }
      }
      const rect = rects[0]
      return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, width: rect.width, height: rect.height, inViewport: false, viewport }
    },
    rect(element) {
      return rectOf(element)
    },
    // "done" or a description of the element that would receive the click instead.
    hitTest(element, x, y) {
      const target = this.inj.retarget(element, "button-link")
      if (!target || !target.isConnected) return "notconnected"
      const result = this.inj.expectHitTarget({ x, y }, target)
      if (result === "done") return "done"
      // A <label> for this control placed over it (a floating label): clicking the label focuses or activates the
      // control, so it is not covering it. Look in the element's own root, shadow DOM included.
      const root = element.getRootNode()
      const hit = root && typeof root.elementFromPoint === "function" ? root.elementFromPoint(x, y) : null
      const label = hit && typeof hit.closest === "function" ? hit.closest("label") : null
      if (label && label.control && (label.control === target || label.control === element)) return "done"
      return result.hitTargetDescription
    },
    // Where the iframe's content box starts in this document's viewport, and how much a CSS transform on the iframe
    // (or its ancestors) scales its content: a point at (x, y) in the frame is at (x * scaleX, y * scaleY) from there.
    frameOffset(element) {
      const rect = element.getBoundingClientRect()
      const style = getComputedStyle(element)
      const scaleX = element.offsetWidth > 0 && rect.width > 0 ? rect.width / element.offsetWidth : 1
      const scaleY = element.offsetHeight > 0 && rect.height > 0 ? rect.height / element.offsetHeight : 1
      return {
        x: rect.left + (element.clientLeft + parseFloat(style.paddingLeft || "0")) * scaleX,
        y: rect.top + (element.clientTop + parseFloat(style.paddingTop || "0")) * scaleY,
        scaleX,
        scaleY,
      }
    },
    viewport() {
      return { width: document.documentElement.clientWidth || innerWidth, height: document.documentElement.clientHeight || innerHeight, scrollX, scrollY }
    },

    // Input preparation.
    fill(element, value) {
      this.checkField(element)
      return this.inj.fill(element, value)
    },
    focus(element) {
      return this.inj.focusNode(element, true)
    },
    // Focuses a field for typing. A field that wasn't focused gets its caret at the end, so typed text appends;
    // a focused one keeps its caret and selection.
    focusForTyping(element) {
      const target = this.inj.retarget(element, "follow-label") || element
      let active = document.activeElement
      while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement
      if (active === target) return "ok"
      const result = this.inj.focusNode(target, false)
      if (result !== "done") return result
      this.caretToEnd(target)
      return "ok"
    },
    // Puts the caret after the field's text (inputs, textareas, contenteditable).
    caretToEnd(element) {
      const target = this.inj.retarget(element, "follow-label") || element
      try {
        if ((target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) && typeof target.value === "string") {
          const end = target.value.length
          target.setSelectionRange(end, end)
        } else if (target.isContentEditable) {
          const range = document.createRange()
          range.selectNodeContents(target)
          range.collapse(false)
          const selection = target.ownerDocument.getSelection()
          selection.removeAllRanges()
          selection.addRange(range)
        }
      } catch {}
    },
    // Whether a person would click the element to type into it: text fields, textareas and contenteditable. A click
    // on a button, link, checkbox or select activates it, so press/type focus those without one.
    isTextEntry(element) {
      const target = this.inj.retarget(element, "follow-label") || element
      if (target instanceof HTMLTextAreaElement) return true
      if (target instanceof HTMLInputElement) return !clickActivatedInputTypes.has(target.type.toLowerCase())
      return target.isContentEditable === true
    },
    // Whether a fill result may show the value: not for passwords and one-time codes.
    isSecret(element) {
      const target = this.inj.retarget(element, "follow-label") || element
      if (!(target instanceof HTMLInputElement)) return false
      return target.type.toLowerCase() === "password" || /one-time-code|password/.test(target.autocomplete || "")
    },
    optionLabels(element) {
      const select = this.inj.retarget(element, "follow-label")
      if (!(select instanceof HTMLSelectElement)) return []
      return Array.from(select.options).slice(0, 50).map((option) => ({ value: option.value, label: option.label || option.text, disabled: option.disabled }))
    },
    selectText(element) {
      return this.inj.selectText(element)
    },
    isChecked(element) {
      const result = this.inj.elementState(element, "checked")
      return result.matches
    },
    selectOptions(element, options) {
      this.checkField(element)
      return this.inj.selectOptions(element, options)
    },
    fileInput(element) {
      const target = this.inj.retarget(element, "follow-label")
      if (target instanceof HTMLInputElement && target.type.toLowerCase() === "file") return target
      return "not-file-input"
    },
    // Checks a file input before browse hands it paths on disk; the same statuses uploadFinish returns.
    uploadCheck(input, count) {
      if (count > 1 && !input.multiple) return "not-multiple"
      if (input.disabled) return "disabled"
      return "ok"
    },
    // What a probe input holds now, and proof each file opens: the caller awaits this promise. null when a file can't
    // be read (a path on another filesystem), so browse copies instead.
    async uploadFiles(input) {
      const files = []
      for (const file of Array.from(input.files || [])) {
        try {
          await file.slice(0, 1).arrayBuffer()
        } catch {
          return null
        }
        files.push({ name: file.name, size: file.size, lastModified: file.lastModified })
      }
      return files
    },
    // The text of a file input's first file: the page reading a nonce browse just wrote proves it sees this filesystem.
    async uploadText(input) {
      const file = input.files && input.files[0]
      if (!file) return null
      try {
        return await file.text()
      } catch {
        return null
      }
    },
    // A detached file input for probing paths; browse never inserts it into the page.
    uploadProbeInput() {
      const input = document.createElement("input")
      input.type = "file"
      input.multiple = true
      return input
    },
    // Uploads as in-memory files (like Playwright's setInputFiles with buffers): the bytes arrive in base64 chunks,
    // then become File objects assigned through a DataTransfer, with input and change events.
    uploadChunk(id, base64) {
      this.uploads = this.uploads || new Map()
      const binary = atob(base64)
      const bytes = new Uint8Array(binary.length)
      for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
      if (!this.uploads.has(id)) this.uploads.set(id, [])
      this.uploads.get(id).push(bytes)
    },
    uploadFinish(input, files) {
      const uploads = this.uploads || new Map()
      try {
        const check = this.uploadCheck(input, files.length)
        if (check !== "ok") return check
        const transfer = new DataTransfer()
        for (const file of files) {
          transfer.items.add(new File(uploads.get(file.id) || [], file.name, { type: file.mime, lastModified: file.lastModified }))
        }
        input.files = transfer.files
        input.dispatchEvent(new Event("input", { bubbles: true, composed: true }))
        input.dispatchEvent(new Event("change", { bubbles: true }))
        return "ok"
      } finally {
        for (const file of files) uploads.delete(file.id)
      }
    },
    uploadAbort(ids) {
      for (const id of ids) this.uploads?.delete(id)
    },
    // The focused element, through shadow roots; true when it is `element` (or inside it, or a label's control).
    isFocused(element, requireDocumentFocus = false, typing = false) {
      if (typing) this.checkField(element)
      else this.labelled = element instanceof HTMLLabelElement ? { label: element, field: element.control } : null
      const target = typing ? this.keysAt(element) : element instanceof HTMLLabelElement && element.control ? element.control : element
      const active = focused()
      // A frame can retain its active element after the browser has moved focus elsewhere.
      if (requireDocumentFocus) return active === target && document.hasFocus()
      return !!active && (active === target || target.contains(active))
    },
    activeElementIsEditable() {
      const active = focused()
      if (!active || active === document.body) return false
      return active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement || active.isContentEditable === true
    },

    // Scrolling.
    scrollState(element) {
      if (element) return { x: element.scrollLeft, y: element.scrollTop, width: element.scrollWidth, height: element.scrollHeight, clientWidth: element.clientWidth, clientHeight: element.clientHeight }
      const root = document.scrollingElement || document.documentElement
      return { x: scrollX, y: scrollY, width: root.scrollWidth, height: root.scrollHeight, clientWidth: root.clientWidth, clientHeight: root.clientHeight }
    },
    // The scroller a wheel at this point moves: the innermost one that can still go that way, through shadow roots.
    // Report the document over an embedded page whose own scroll position isn't available here.
    scrollerAt(x, y, dx, dy) {
      let element = document.elementFromPoint(x, y)
      for (let inner; (inner = element?.shadowRoot?.elementFromPoint(x, y)) && inner !== element;) element = inner
      if (["iframe", "frame", "object", "embed"].includes(element?.localName)) return "none"
      return this.scrollerOf(element, dx, dy)
    },
    scrollerOf(element, dx, dy) {
      const takes = (delta, overflow, chain, at, client, size, reversed) => {
        if (!delta || !/(auto|scroll|overlay)/.test(overflow)) return false
        // A reversed scroller (right-to-left, a chat drawn from the bottom) counts from 0 down.
        const from = reversed ? client - size : 0
        // One that keeps the wheel to itself stops it even at its end.
        return chain !== "auto" || (delta > 0 ? at < from + size - client - 1 : at > from + 1)
      }
      const roots = [document.scrollingElement, document.documentElement, document.body]
      for (let e = element; e && !roots.includes(e); e = e.assignedSlot ?? e.parentElement ?? e.getRootNode().host) {
        const style = getComputedStyle(e)
        if (takes(dy, style.overflowY, style.overscrollBehaviorY, e.scrollTop, e.clientHeight, e.scrollHeight, style.flexDirection === "column-reverse") ||
            takes(dx, style.overflowX, style.overscrollBehaviorX, e.scrollLeft, e.clientWidth, e.scrollWidth, style.direction === "rtl")) return e
      }
      return "none"
    },
    // A viewport point over the page's own scroller, not inside a nested scrollable area; null when none is found.
    pageScrollPoint() {
      const root = document.scrollingElement || document.documentElement
      const nested = (element) => {
        for (let e = element; e && e !== root && e !== document.body && e !== document.documentElement; e = e.parentElement) {
          const style = getComputedStyle(e)
          const scrollsY = /(auto|scroll|overlay)/.test(style.overflowY) && e.scrollHeight > e.clientHeight + 1
          const scrollsX = /(auto|scroll|overlay)/.test(style.overflowX) && e.scrollWidth > e.clientWidth + 1
          if (scrollsY || scrollsX) return true
        }
        return false
      }
      const width = innerWidth, height = innerHeight
      const points = [[0.5, 0.5]]
      for (const fy of [0.3, 0.7, 0.15, 0.85]) for (const fx of [0.5, 0.25, 0.75, 0.1, 0.9]) points.push([fx, fy])
      for (const [fx, fy] of points) {
        const x = Math.round(width * fx), y = Math.round(height * fy)
        const element = document.elementFromPoint(x, y)
        if (element && element.localName !== "iframe" && !nested(element)) return { x, y }
      }
      return null
    },
    scrollTo(element, edge) {
      const target = element || document.scrollingElement || document.documentElement
      if (edge === "top") target.scrollTo({ top: 0, behavior: "instant" })
      else if (edge === "bottom") target.scrollTo({ top: target.scrollHeight, behavior: "instant" })
      else if (edge === "left") target.scrollTo({ left: 0, behavior: "instant" })
      else if (edge === "right") target.scrollTo({ left: target.scrollWidth, behavior: "instant" })
    },

    // Whether code parses as an async function body; compiling runs nothing. null when a policy blocks compiling.
    parses(body) {
      try {
        new (Object.getPrototypeOf(async function () {}).constructor)(body)
        return true
      } catch (error) {
        return error instanceof SyntaxError ? false : null
      }
    },

    // Page state.
    async nextFrame(timeout) {
      // A background tab can miss frames even on a visible workspace.
      const visible = document.visibilityState === "visible"
      if (await nextFrame(timeout)) return true
      return visible && document.visibilityState === "visible" ? false : "hidden"
    },
    // status and redirects come from the navigation timing entry (redirectCount only counts same-origin redirects);
    // Chrome's error page reports the HTTP status or net error it shows.
    frameInfo() {
      const info = { url: location.href, origin: location.origin, title: document.title, readyState: document.readyState, platform: navigator.platform, contentType: document.contentType }
      const entry = performance.getEntriesByType?.("navigation")?.[0]
      if (entry?.responseStatus) info.status = entry.responseStatus
      if (entry?.redirectCount) info.redirects = entry.redirectCount
      if (location.protocol === "chrome-error:") {
        const text = document.body?.innerText || ""
        info.errorPage = true
        const http = /HTTP ERROR (\d{3})/.exec(text)
        if (http) info.status = Number(http[1])
        const net = /\b(ERR_[A-Z_]+)\b/.exec(text)
        if (net) info.netError = `net::${net[1]}`
      }
      return info
    },
    // Like Playwright's text=: whitespace-normalized, case-insensitive substring unless exact.
    hasText(text, exact) {
      const body = document.body
      if (!body) return false
      const content = body.innerText || ""
      if (exact) return content.includes(text)
      const normalize = (value) => value.replace(/\s+/g, " ").trim().toLowerCase()
      return normalize(content).includes(normalize(text))
    },
    // Resolves once the document is quiet for `quietMs`, or after `maxMs` at most.
    quiet(quietMs, maxMs) {
      return new Promise((resolve) => {
        let quietTimer = setTimeout(done, quietMs)
        const maxTimer = setTimeout(done, maxMs)
        const observer = new MutationObserver(() => {
          clearTimeout(quietTimer)
          quietTimer = setTimeout(done, Math.min(quietMs, 55))
        })
        function done() {
          observer.disconnect()
          clearTimeout(quietTimer)
          clearTimeout(maxTimer)
          resolve(true)
        }
        if (document.body) observer.observe(document.body, { childList: true, subtree: true, attributes: true })
        else done()
      })
    },

    // Resolves with { epoch } once the document (text included) has not changed for `quietMs`, or after `maxMs` at
    // most. It keeps counting changes until the next capture, which reports the epoch it ran at.
    domQuiet(quietMs, maxMs) {
      if (document.visibilityState !== "visible") {
        // On a hidden tab without focus emulation, Chrome throttles setTimeout to ~1 Hz. Arm the tail observer and
        // let the Rust settle loop wait out quietMs using an unthrottled sleep instead.
        armDomTail()
        return Promise.resolve({ epoch: dom.epoch, hidden: true, scripts: Boolean(document.scripts?.length) })
      }
      domEpoch()
      return new Promise((resolve) => {
        let finished = false
        const observer = new MutationObserver(() => {
          dom.epoch++
          if (finished) return
          clearTimeout(quietTimer)
          quietTimer = setTimeout(done, quietMs)
        })
        let quietTimer = setTimeout(done, quietMs)
        const maxTimer = setTimeout(done, maxMs)
        function done() {
          if (finished) return
          finished = true
          clearTimeout(quietTimer)
          clearTimeout(maxTimer)
          if (observer.takeRecords().length) dom.epoch++
          domEpoch()
          dom.tail = observer
          dom.timer = setTimeout(domEpoch, 5000)
          resolve({ epoch: dom.epoch })
        }
        observer.observe(document, { childList: true, subtree: true, attributes: true, characterData: true })
      })
    },

    // Bot-challenge probe (cli/src/execute/challenge-detection.ts).
    probe(selectors) {
      const body = document.body
      const text = body ? body.innerText ?? "" : ""
      const matched = []
      const visible = []
      for (const selector of selectors) {
        let element = null
        try { element = document.querySelector(selector) } catch { element = null }
        if (!element) continue
        matched.push(selector)
        const rect = element.getBoundingClientRect()
        if (rect.width > 0 && rect.height > 0) visible.push(selector)
      }
      return {
        url: location.href,
        title: document.title.slice(0, 300),
        text: text.slice(0, 3000),
        textLength: text.length,
        scriptSrcs: Array.from(document.scripts, (script) => script.src).filter(Boolean).slice(0, 50),
        selectors: matched,
        visibleSelectors: visible,
      }
    },

    // WebMCP (cli/src/execute/webmcp.ts).
    // A method's source, so it can run in the page's main world for WebMCP polyfills the isolated world can't see.
    methodSource(name) {
      return String(this[name])
    },
    webmcpList() {
      const context = document.modelContext ?? navigator.modelContext
      if (!context?.getTools) return null
      return Promise.resolve(context.getTools()).then((tools) => tools
        .filter((tool) => !("window" in tool) || tool.window === window)
        .map((tool) => {
          let inputSchema = tool.inputSchema
          if (typeof inputSchema === "string") {
            try { inputSchema = JSON.parse(inputSchema) } catch { inputSchema = undefined }
          }
          return {
            name: typeof tool.name === "string" ? tool.name : "",
            ...(typeof tool.title === "string" ? { title: tool.title } : {}),
            description: typeof tool.description === "string" ? tool.description : "",
            ...(inputSchema === undefined ? {} : { inputSchema }),
            ...(tool.annotations ? {
              annotations: {
                readOnly: Boolean(tool.annotations.readOnlyHint ?? tool.annotations.readOnly),
                untrustedContent: Boolean(tool.annotations.untrustedContentHint ?? tool.annotations.untrustedContent),
                consequential: Boolean(tool.annotations.consequentialHint ?? tool.annotations.consequential),
              },
            } : {}),
            ...(typeof tool.origin === "string" ? { origin: tool.origin } : {}),
          }
        }))
    },
    webmcpCall(name, inputJson) {
      const isInputEncodingError = (error) => {
        const message = typeof error === "object" && error !== null && "message" in error ? String(error.message) : String(error)
        return message.includes("parameter 2 is not of type 'object'") || message.includes("Failed to parse input arguments")
      }
      const context = document.modelContext ?? navigator.modelContext
      if (!context?.getTools) throw new Error("WebMCP is not available on this page")
      return Promise.resolve(context.getTools()).then(async (tools) => {
        const tool = tools.filter((candidate) => !("window" in candidate) || candidate.window === window)
          .find((candidate) => candidate.name === name)
        if (!tool) throw new Error(`WebMCP tool ${JSON.stringify(name)} is not registered in this frame`)
        const input = JSON.parse(inputJson)
        let result
        if (context.executeTool) {
          try {
            result = await context.executeTool(tool, input)
          } catch (error) {
            if (!isInputEncodingError(error)) throw error
            result = await context.executeTool(tool, inputJson)
          }
        } else if (context.invokeTool) {
          result = await context.invokeTool(name, input)
        } else {
          throw new Error("WebMCP tool execution is not available on this page")
        }
        if (typeof result !== "string") return result ?? null
        try { return JSON.parse(result) } catch { return result }
      })
    },
  }
})()
