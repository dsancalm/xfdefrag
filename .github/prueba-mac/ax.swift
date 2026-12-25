// Lo que hace un lector de pantalla y un ratón, por órdenes en la entrada estándar.
import AppKit
import ApplicationServices
setbuf(stdout, nil)
let app = AXUIElementCreateApplication(pid_t(CommandLine.arguments[1])!)
func get(_ e: AXUIElement, _ a: String) -> CFTypeRef? { var v: CFTypeRef?; return AXUIElementCopyAttributeValue(e, a as CFString, &v) == .success ? v : nil }
func frame(_ e: AXUIElement) -> [Double] {
    var p = CGPoint.zero, s = CGSize.zero
    if let v = get(e, "AXPosition") { AXValueGetValue(v as! AXValue, .cgPoint, &p) }
    if let v = get(e, "AXSize") { AXValueGetValue(v as! AXValue, .cgSize, &s) }
    return [p.x, p.y, s.width, s.height].map(Double.init)
}
func walk(_ e: AXUIElement, _ out: inout [[String: Any]], _ depth: Int) {
    if depth > 40 { return }
    var n: [String: Any] = ["box": frame(e)]
    for (k, a) in [("role", "AXRole"), ("title", "AXTitle"), ("desc", "AXDescription"), ("help", "AXHelp"), ("sub", "AXSubrole")] { if let s = get(e, a) as? String, !s.isEmpty { n[k] = s } }
    if let v = get(e, "AXValue") { n["value"] = (v as? String) ?? (v as? NSNumber)?.stringValue ?? "" }
    n["on"] = (get(e, "AXEnabled") as? Bool) ?? true; n["focus"] = (get(e, "AXFocused") as? Bool) ?? false
    out.append(n)
    for c in (get(e, "AXChildren") as? [AXUIElement]) ?? [] { walk(c, &out, depth + 1) }
}
func mouse(_ t: CGEventType, _ p: CGPoint) { CGEvent(mouseEventSource: nil, mouseType: t, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap) }
func say(_ o: Any) { print(String(data: try! JSONSerialization.data(withJSONObject: o), encoding: .utf8)!) }
while let l = readLine() {
    let a = l.split(separator: " ", maxSplits: 5).map(String.init)
    let n = a.dropFirst().compactMap(Double.init)
    switch a[0] {
    case "dump":
        var out: [[String: Any]] = []
        for w in (get(app, "AXWindows") as? [AXUIElement]) ?? [] { walk(w, &out, 0) }
        say(out)
    case "menu": // cada menú con lo que lleva: nombre, tecla y si está encendido
        var out: [[String: Any]] = []
        for m in (get(app, "AXMenuBar").flatMap { get($0 as! AXUIElement, "AXChildren") } as? [AXUIElement]) ?? [] {
            var items: [String] = []
            for l in (get(m, "AXChildren") as? [AXUIElement]) ?? [] { for i in (get(l, "AXChildren") as? [AXUIElement]) ?? [] { items.append("\(get(i, "AXTitle") as? String ?? "") [\(get(i, "AXMenuItemCmdChar") as? String ?? "")] \((get(i, "AXEnabled") as? Bool) ?? false)") } }
            out.append(["menu": get(m, "AXTitle") as? String ?? "", "items": items, "box": frame(m)])
        }
        say(out)
    case "move": mouse(.mouseMoved, CGPoint(x: n[0], y: n[1])); say([1])
    case "click":
        let p = CGPoint(x: n[0], y: n[1]); mouse(.mouseMoved, p); usleep(120_000); mouse(.leftMouseDown, p); usleep(60_000); mouse(.leftMouseUp, p); say([1])
    case "scroll": mouse(.mouseMoved, CGPoint(x: n[0], y: n[1])); usleep(50_000)
        CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: Int32(n[2]), wheel2: 0, wheel3: 0)?.post(tap: .cghidEventTap); say([1])
    case "key": // código, 1 = ⌘, 2 = ⇧
        // la tecla ⌘ se pulsa de verdad: Slint cuenta lo que baja y sube, no las marcas del evento
        func cmd(_ d: Bool) { if Int(n[1]) & 1 != 0 { let e = CGEvent(keyboardEventSource: nil, virtualKey: 55, keyDown: d); e?.flags = d ? .maskCommand : []; e?.post(tap: .cghidEventTap); usleep(40_000) } }
        cmd(true); defer { cmd(false) }
        for d in [true, false] { let e = CGEvent(keyboardEventSource: nil, virtualKey: UInt16(n[0]), keyDown: d); var f: CGEventFlags = []; if Int(n[1]) & 1 != 0 { f.insert(.maskCommand) }; if Int(n[1]) & 2 != 0 { f.insert(.maskShift) }; e?.flags = f; e?.post(tap: .cghidEventTap); usleep(40_000) }; say([1])
    case "type":
        let u = Array(l.dropFirst(5).utf16)
        for d in [true, false] { let e = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: d); e?.keyboardSetUnicodeString(stringLength: u.count, unicodeString: u); e?.flags = []; e?.post(tap: .cghidEventTap); usleep(40_000) }; say([1])
    case "size":
        var s = CGSize(width: n[0], height: n[1]), p = CGPoint(x: 60, y: 60)
        for w in (get(app, "AXWindows") as? [AXUIElement]) ?? [] { AXUIElementSetAttributeValue(w, "AXPosition" as CFString, AXValueCreate(.cgPoint, &p)!); AXUIElementSetAttributeValue(w, "AXSize" as CFString, AXValueCreate(.cgSize, &s)!) }; say([1])
    case "front": NSRunningApplication(processIdentifier: pid_t(CommandLine.arguments[1])!)?.activate(options: [.activateAllWindows, .activateIgnoringOtherApps]); say([1])
    default: say(["?"])
    }
}
