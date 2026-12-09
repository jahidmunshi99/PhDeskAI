// Menu-bar (template) icon: 36x36 px (18pt @2x), black on transparent; macOS recolours it.
// Speech-bubble outline with </> inside, matching the app icon.  swift make-tray.swift out.png
import AppKit
let px = 36
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8, samplesPerPixel: 4,
                           hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
NSColor.black.setStroke()
let bubble = NSBezierPath(roundedRect: CGRect(x: 3, y: 9, width: 30, height: 22), xRadius: 7, yRadius: 7)
bubble.lineWidth = 2.6
bubble.stroke()
let tail = NSBezierPath()
tail.move(to: CGPoint(x: 9, y: 10)); tail.line(to: CGPoint(x: 6, y: 3)); tail.line(to: CGPoint(x: 15, y: 9.5))
tail.lineWidth = 2.6; tail.lineJoinStyle = .round; tail.stroke()
let cfg = NSImage.SymbolConfiguration(pointSize: 13, weight: .bold).applying(.init(paletteColors: [NSColor.black]))
if let sym = NSImage(systemSymbolName: "chevron.left.forwardslash.chevron.right", accessibilityDescription: nil)?.withSymbolConfiguration(cfg) {
    let sz = sym.size, scale = min(20 / sz.width, 11 / sz.height)
    sym.draw(in: CGRect(x: 18 - sz.width * scale / 2, y: 20 - sz.height * scale / 2, width: sz.width * scale, height: sz.height * scale))
}
NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
