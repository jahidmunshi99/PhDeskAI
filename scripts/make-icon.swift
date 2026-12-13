// Renders PhDeskAI's 1024px app icon (Big Sur grid: 824pt body in a 1024 canvas), same tile family as BHDisplay.
// Then:  cd app && npx tauri icon ../scripts/AppIcon-1024.png
import AppKit

let bhTop = NSColor(srgbRed: 0.051, green: 0.431, blue: 0.992, alpha: 1)  // #0d6efd
let bhBot = NSColor(srgbRed: 0.035, green: 0.282, blue: 0.702, alpha: 1)  // #0948b3

func render(_ px: Int) -> Data {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8, samplesPerPixel: 4,
                               hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let ctx = NSGraphicsContext.current!.cgContext
    let s = CGFloat(px) / 1024
    ctx.scaleBy(x: s, y: s)

    let body = CGRect(x: 100, y: 100, width: 824, height: 824)
    let tile = NSBezierPath(roundedRect: body, xRadius: 185, yRadius: 185)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -12), blur: 28, color: NSColor.black.withAlphaComponent(0.28).cgColor)
    bhBot.setFill(); tile.fill()
    ctx.restoreGState()
    ctx.saveGState(); tile.addClip()
    // BH family blue, same as BHServe / BHChat: #0d6efd → #0948b3.
    NSGradient(colors: [bhTop, bhBot])!.draw(in: body, angle: -90)
    NSGradient(colors: [NSColor.white.withAlphaComponent(0.20), NSColor.white.withAlphaComponent(0)])!
        .draw(in: CGRect(x: 100, y: 560, width: 824, height: 364), angle: -90)
    ctx.restoreGState()

    // Speech bubble with a tail.
    let bubble = NSBezierPath(roundedRect: CGRect(x: 210, y: 330, width: 604, height: 430), xRadius: 110, yRadius: 110)
    let tail = NSBezierPath()
    tail.move(to: CGPoint(x: 300, y: 350)); tail.line(to: CGPoint(x: 250, y: 228)); tail.line(to: CGPoint(x: 420, y: 340)); tail.close()
    bubble.append(tail)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 24, color: NSColor.black.withAlphaComponent(0.35).cgColor)
    NSColor.white.setFill(); bubble.fill()
    ctx.restoreGState()

    // Code glyph inside.
    let cfg = NSImage.SymbolConfiguration(pointSize: 260, weight: .bold)
        .applying(.init(paletteColors: [bhTop]))
    if let sym = NSImage(systemSymbolName: "chevron.left.forwardslash.chevron.right", accessibilityDescription: nil)?.withSymbolConfiguration(cfg) {
        let sz = sym.size, scale = min(400 / sz.width, 240 / sz.height)
        sym.draw(in: CGRect(x: 512 - sz.width * scale / 2, y: 545 - sz.height * scale / 2, width: sz.width * scale, height: sz.height * scale))
    }
    // Spark (the AI) on the corner.
    let spark = NSImage.SymbolConfiguration(pointSize: 200, weight: .bold)
        .applying(.init(paletteColors: [NSColor.white.withAlphaComponent(0.95)]))
    if let sym = NSImage(systemSymbolName: "sparkle", accessibilityDescription: nil)?.withSymbolConfiguration(spark) {
        let sz = sym.size, scale = 130 / max(sz.width, sz.height)
        sym.draw(in: CGRect(x: 818 - sz.width * scale / 2, y: 843 - sz.height * scale / 2, width: sz.width * scale, height: sz.height * scale))
    }
    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

let out = URL(fileURLWithPath: CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "AppIcon-1024.png")
do { try render(1024).write(to: out) } catch { FileHandle.standardError.write("cannot write \(out.path): \(error)\n".data(using: .utf8)!); exit(1) }
