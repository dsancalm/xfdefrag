// Pone la pantalla del Mac en un modo Retina, si tiene alguno.
import CoreGraphics
let d = CGMainDisplayID()
let all = CGDisplayCopyAllDisplayModes(d, [kCGDisplayShowDuplicateLowResolutionModes: true] as CFDictionary) as! [CGDisplayMode]
for m in all { print(m.width, m.height, "→", m.pixelWidth, m.pixelHeight, m.refreshRate) }
if let m = all.filter({ $0.pixelWidth == 2 * $0.width && $0.width >= 1150 }).min(by: { $0.width < $1.width }) {
    var c: CGDisplayConfigRef?; CGBeginDisplayConfiguration(&c); CGConfigureDisplayWithDisplayMode(c, d, m, nil)
    print("elegido", m.width, m.height, CGCompleteDisplayConfiguration(c, .forSession).rawValue)
} else { print("sin modos Retina") }
