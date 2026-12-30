// Evaluated once before the first authorized script. Neither the Rust bridge nor
// the clock reference is placed on globalThis. Element identity is per context.
(function install(native, clock) {
    const elements = new Map(), ids = new WeakMap(), handlers = new WeakMap()
    let treeVersion = 0
    const raw = (op, id = 0, name = "", value = "") => {
        const result = native(op, id, String(name), String(value))
        if (op === "replace" || op === "append" || op === "insertBefore" || op === "replaceChildren" || op === "remove") treeVersion++
        return result
    }
    const key = el => {
        if (!ids.has(el)) throw new TypeError("Stale element")
        return ids.get(el)
    }
    const wrap = n => {
        if (n == null || n === "") return null
        const id = Number(n)
        if (!elements.has(id)) {
            const el = new Element()
            elements.set(id, el)
            ids.set(el, id)
        }
        return elements.get(id)
    }
    const wrapList = list => list ? list.split(",").map(wrap) : []
    const query = s => wrapList(raw("query", 0, s))
    let count = 0
    const events = new Set(["click", "input", "change", "keydown", "keyup", "focus", "blur", "focusin", "focusout"])
    class Target {
        addEventListener(type, fn, options) {
            if (!events.has(type) || typeof fn !== "function" || options === true || options?.capture)
                throw new TypeError("Unsupported event listener")
            if (!handlers.has(this)) handlers.set(this, new Map())
            const all = handlers.get(this)
            if (!all.has(type)) all.set(type, new Map())
            if (all.get(type).has(fn)) return
            if (count >= 2048) throw new RangeError("Listener limit")
            all.get(type).set(fn, !!options?.once)
            count++
        }
        removeEventListener(type, fn) {
            if (handlers.get(this)?.get(type)?.delete(fn)) count--
        }
    }
    const fireEvent = (target, type, value = "", meta = null) => {
        const path = []
        for (let e = target; e; e = e.parentElement) path.push(e)
        if (raw("connected", key(target)) != null) path.push(document)
        let stopped = false
        const event = {
            type, target, currentTarget: null, key: value, defaultPrevented: false,
            clientX: meta ? meta.clientX : 0,
            clientY: meta ? meta.clientY : 0,
            ctrlKey: meta ? !!meta.ctrlKey : false,
            shiftKey: meta ? !!meta.shiftKey : false,
            altKey: meta ? !!meta.altKey : false,
            metaKey: meta ? !!meta.metaKey : false,
            preventDefault() { this.defaultPrevented = true },
            stopPropagation() { stopped = true }
        }
        for (const e of path) {
            event.currentTarget = e
            const listeners = handlers.get(e)?.get(type)
            if (listeners) for (const [fn, once] of [...listeners]) {
                if (!listeners.has(fn)) continue
                if (once) e.removeEventListener(type, fn)
                fn.call(e, event)
            }
            if (stopped || type === "focus" || type === "blur") break
        }
        return !event.defaultPrevented
    }
    const dispatch = (node, type, value = "", detail = null) => {
        const target = wrap(node)
        if (!target) throw new TypeError("Unsupported event")
        const id = key(target)
        const meta = detail && typeof detail === "object"
            ? {
                clientX: Number(detail.clientX) || 0,
                clientY: Number(detail.clientY) || 0,
                ctrlKey: !!detail.ctrlKey,
                shiftKey: !!detail.shiftKey,
                altKey: !!detail.altKey,
                metaKey: !!detail.metaKey,
            }
            : null
        if (type === "select") {
            const changed = raw("selectOption", id, "", value)
            if (changed == null) return false
            fireEvent(target, "input", "")
            fireEvent(target, "change", "")
            return true
        }
        if (!events.has(type)) throw new TypeError("Unsupported event")
        if (type === "click") {
            const state = raw("activateControl", id)
            if (state === "disabled") return false
            const allowed = fireEvent(target, "click", value, meta)
            if (state != null) {
                if (!allowed) {
                    raw("revertControl", id, "", state)
                } else {
                    const info = JSON.parse(state)
                    if (info.kind === "checkbox" || !info.was) {
                        fireEvent(target, "input", "")
                        fireEvent(target, "change", "")
                    }
                }
            }
            return allowed
        }
        if (type === "input" || type === "change") {
            if (raw("disabled", id) != null) return false
            const tag = raw("tag", id)
            const inputType = (raw("read", id, "type") || "").toLowerCase()
            if (tag !== "select" && !(tag === "input" && (inputType === "checkbox" || inputType === "radio"))) {
                target.value = value
            }
        }
        return fireEvent(target, type, value, meta)
    }
    const tokens = el => new Set(el.className.split(/\s+/).filter(Boolean))
    function classList(el) {
        function change(add, names) {
            const list = tokens(el)
            for (const n of names) {
                if (!n || /\s/.test(n)) throw new TypeError("Expected class token")
                if (add) list.add(n)
                else list.delete(n)
            }
            el.className = [...list].join(" ")
        }
        return {
            add: (...names) => change(true, names),
            remove: (...names) => change(false, names),
            contains: name => tokens(el).has(name),
            toggle(name, force = !tokens(el).has(name)) { change(!!force, [name]); return !!force }
        }
    }
    const cssName = name => name.replace(/[A-Z]/g, c => "-" + c.toLowerCase())
    function style(el) {
        function props() {
            const pairs = (el.getAttribute("style") || "").split(";").filter(s => s.includes(":"))
            return new Map(pairs.map(s => [s.slice(0, s.indexOf(":")).trim(), s.slice(s.indexOf(":")+1).trim()]))
        }
        const methods = {
            setProperty(name, value) {
                if (!/^[a-z-]+$/.test(name) || /[;{}]/.test(value)) throw new TypeError("Invalid style")
                const map = props()
                if (value === "") map.delete(name)
                else map.set(name, value)
                el.setAttribute("style", [...map].map(([k, v]) => k + ":" + v).join(";"))
            },
            removeProperty: name => methods.setProperty(name, ""),
            getPropertyValue: name => props().get(name) || ""
        }
        return new Proxy(methods, {
            get: (obj, n) => obj[n] ?? obj.getPropertyValue(cssName(n)),
            set(obj, n, v) { obj.setProperty(cssName(n), String(v)); return true }
        })
    }
    // Keep indexed access and iteration live without crossing the bridge on
    // every property access in a loop over the same set of children.
    const collections = new WeakMap(), optionLists = new WeakMap(), datasets = new WeakMap()
    function liveList(id, op) {
        let version, items
        const list = () => {
            if (version !== treeVersion) {
                items = wrapList(raw(op, id))
                version = treeVersion
            }
            return items
        }
        return new Proxy({
            get length() { return list().length },
            item(i) { return list()[i >>> 0] ?? null },
            *[Symbol.iterator]() {
                for (let i = 0; i < list().length; i++) yield list()[i]
            }
        }, {
            get(obj, prop) {
                return typeof prop === "string" && /^(0|[1-9]\d*)$/.test(prop) ? list()[prop] : obj[prop]
            },
            set() { return false }
        })
    }
    function dataset(id) {
        const attr = prop => "data-" + cssName(prop)
        const valid = prop => typeof prop === "string" && !/-[a-z]/.test(prop)
        const read = prop => valid(prop) ? raw("read", id, attr(prop)) ?? undefined : undefined
        return new Proxy(Object.create(null), {
            get: (_, prop) => read(prop),
            has: (_, prop) => read(prop) !== undefined,
            set(_, prop, value) {
                if (!valid(prop) || /[\s"'<>\/=\0]/.test(prop)) throw new TypeError("Invalid dataset key")
                raw("write", id, attr(prop), String(value))
                return true
            },
            deleteProperty(_, prop) {
                if (valid(prop)) raw("clear", id, attr(prop))
                return true
            },
            ownKeys() {
                return JSON.parse(raw("dataKeys", id)).map(k => k.replace(/-([a-z])/g, (_, c) => c.toUpperCase()))
            },
            getOwnPropertyDescriptor(_, prop) {
                const value = read(prop)
                if (value !== undefined) return { value, writable: true, enumerable: true, configurable: true }
            },
            defineProperty() { return false },
            preventExtensions() { return false }
        })
    }
    class Element extends Target {
        get tagName() { return raw("tag", key(this)).toUpperCase() }
        get parentElement() { return wrap(raw("parent", key(this))) }
        get firstElementChild() { return wrap(raw("first", key(this))) }
        get nextElementSibling() { return wrap(raw("next", key(this))) }
        get children() {
            if (!collections.has(this)) collections.set(this, liveList(key(this), "children"))
            return collections.get(this)
        }
        get options() {
            if (raw("tag", key(this)) !== "select") return undefined
            if (!optionLists.has(this)) optionLists.set(this, liveList(key(this), "options"))
            return optionLists.get(this)
        }
        get dataset() {
            if (!datasets.has(this)) datasets.set(this, dataset(key(this)))
            return datasets.get(this)
        }
        matches(selector) { return raw("matches", key(this), selector) != null }
        closest(selector) { return wrap(raw("closest", key(this), selector)) }
        get textContent() { return raw("text", key(this)) }
        set textContent(s) { raw("replace", key(this), "", s ?? "") }
        set innerHTML(_) { throw new TypeError("HTML injection disabled") }
        get innerHTML() { throw new TypeError("Unsupported API") }
        getAttribute(k) { return raw("read", key(this), k.toLowerCase()) ?? null }
        hasAttribute(k) { return this.getAttribute(k) !== null }
        setAttribute(k, v) { raw("write", key(this), k.toLowerCase(), v) }
        removeAttribute(k) { raw("clear", key(this), k.toLowerCase()) }
        appendChild(el) { raw("append", key(this), key(el)); return el }
        insertBefore(el, ref = null) {
            const childId = key(el)
            const refId = ref == null ? "" : String(key(ref))
            raw("insertBefore", key(this), childId, refId)
            return el
        }
        replaceChildren(...nodes) {
            const items = nodes.map(item => {
                if (typeof item === "string") return item
                if (ids.has(item)) return ids.get(item)
                throw new TypeError("Expected element or string")
            })
            raw("replaceChildren", key(this), "", JSON.stringify(items))
        }
        getBoundingClientRect() {
            const [x, y, width, height] = JSON.parse(raw("rect", key(this)))
            return { x, y, width, height, top: y, right: x + width, bottom: y + height, left: x }
        }
        remove() { raw("remove", key(this)) }
        click() { dispatch(key(this), "click", "") }
        get classList() { return classList(this) }
        get style() { return style(this) }
    }
    for (const [name, attr] of [["id","id"], ["className","class"], ["name","name"]]) {
        Object.defineProperty(Element.prototype, name, {
            get() { return this.getAttribute(attr) ?? "" },
            set(v) { this.setAttribute(attr, v) }
        })
    }
    Object.defineProperty(Element.prototype, "type", {
        get() {
            const t = this.getAttribute("type")
            if (t !== null) return t.toLowerCase()
            return this.tagName === "INPUT" ? "text" : ""
        },
        set(v) { this.setAttribute("type", v) }
    })
    Object.defineProperty(Element.prototype, "value", {
        get() { return raw("getValue", key(this)) ?? "" },
        set(v) { raw("setValue", key(this), "", v ?? "") }
    })
    Object.defineProperty(Element.prototype, "checked", {
        get() { return raw("getChecked", key(this)) != null },
        set(v) { raw("setChecked", key(this), "", v ? "1" : "0") }
    })
    Object.defineProperty(Element.prototype, "selected", {
        get() {
            const v = raw("getSelected", key(this))
            return v === null ? undefined : v === "1"
        },
        set(v) { raw("setSelected", key(this), "", v ? "1" : "0") }
    })
    Object.defineProperty(Element.prototype, "selectedIndex", {
        get() {
            const v = raw("getSelectedIndex", key(this))
            return v === null ? undefined : Number(v)
        },
        set(v) {
            const n = Math.trunc(Number(v))
            raw("setSelectedIndex", key(this), "", Number.isFinite(n) ? String(n) : "-1")
        }
    })
    for (const attr of ["hidden", "disabled"]) {
        Object.defineProperty(Element.prototype, attr, {
            get() { return this.hasAttribute(attr) },
            set(v) { if (v) this.setAttribute(attr, "true"); else this.removeAttribute(attr) }
        })
    }
    class Document extends Target {
        get body() { return this.querySelector("body") }
        getElementById(s) { return wrap(raw("byId", 0, s)) }
        createElement(tag) { return wrap(raw("create", 0, tag.toLowerCase())) }
        querySelector(s) { return query(s)[0] ?? null }
        querySelectorAll(s) { return query(s) }
    }
    const document = new Document()
    const timers = new Map()
    let serial = 0, pausedAt = null, lastFrame = -Infinity
    function schedule(fn, delay, frame, args, repeat = false) {
        if (typeof fn !== "function") throw new TypeError("Expected function")
        const wait = frame ? 34 : Math.max(1, Math.min(2147483647, Number(delay) || 0))
        // Delay conversion may itself schedule a timer.
        if (timers.size >= 64) throw new RangeError("Timer limit")
        const due = clock() + wait
        timers.set(++serial, { fn, due, frame, args, period: repeat ? wait : 0 })
        return serial
    }
    function ready(t) {
        return t.frame ? Math.max(lastFrame + 34, t.due) : t.due
    }
    function pump() {
        const at = clock()
        const due = [...timers].filter(([, t]) => ready(t) <= at)
        for (const [id, t] of due) {
            if (!timers.has(id)) continue
            // An interval keeps its slot during the callback. Reschedule from
            // this wakeup so delayed frames never replay missed ticks.
            if (t.period) t.due = at + t.period
            else timers.delete(id)
            if (t.frame) { lastFrame = at; t.fn.call(globalThis, at) }
            else t.fn.call(globalThis, ...t.args)
        }
    }
    function next() {
        if (!timers.size || pausedAt !== null) return null
        return Math.max(1, Math.ceil(Math.min(...[...timers.values()].map(ready)) - clock()))
    }
    function pause(hidden) {
        if (hidden && pausedAt === null) pausedAt = clock()
        if (!hidden && pausedAt !== null) {
            const elapsed = clock() - pausedAt
            for (const t of timers.values()) t.due += elapsed
            pausedAt = null
        }
    }
    Object.assign(globalThis, {
        document,
        window: globalThis,
        setTimeout: (fn, delay, ...args) => schedule(fn, delay, false, args),
        clearTimeout: id => { timers.delete(id) },
        setInterval: (fn, delay, ...args) => schedule(fn, delay, false, args, true),
        clearInterval: id => { timers.delete(id) },
        requestAnimationFrame: fn => schedule(fn, 0, true, []),
        cancelAnimationFrame: id => { timers.delete(id) }
    })
    return Object.freeze({ dispatch, pump, pause, next })
})
