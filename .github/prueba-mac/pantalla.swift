// Pone la pantalla del Mac en su modo más grande y dice si pide menos movimiento.
import AppKit
let d = CGMainDisplayID()
let all = CGDisplayCopyAllDisplayModes(d, [kCGDisplayShowDuplicateLowResolutionModes: true] as CFDictionary) as! [CGDisplayMode]
if let m = all.max(by: { $0.width * $0.height < $1.width * $1.height }) {
    var c: CGDisplayConfigRef?; CGBeginDisplayConfiguration(&c); CGConfigureDisplayWithDisplayMode(c, d, m, nil)
    print("pantalla", m.width, m.height, CGCompleteDisplayConfiguration(c, .permanently).rawValue)
}
print("menos movimiento:", NSWorkspace.shared.accessibilityDisplayShouldReduceMotion)
