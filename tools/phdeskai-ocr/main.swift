// phdeskai-ocr <image>: prints the text macOS's own text recognition (Vision) finds in a picture, top to bottom.
// PhDeskAI uses it so a local model that cannot see pictures still gets the words in a screenshot. Offline.
// A source written as "<file.pdf>#<page>" (page from 1) is that page of a PDF, drawn as a picture: scanned PDFs.
import Foundation
import ImageIO
import CoreGraphics
import Vision

// Loads a picture upright (EXIF orientation applied) and at most 4000 px on the long side, decoded straight to that
// size, so a small file that would unpack to gigabytes never does. Refuses more than 200 megapixels.
func loadPicture(_ path: String) -> CGImage? {
    if let hash = path.lastIndex(of: "#"), path[..<hash].lowercased().hasSuffix(".pdf"), let n = Int(path[path.index(after: hash)...]) {
        return loadPdfPage(String(path[..<hash]), n)
    }
    guard let isrc = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let props = CGImageSourceCopyPropertiesAtIndex(isrc, 0, nil) as? [CFString: Any],
          let pw = props[kCGImagePropertyPixelWidth] as? Int, let ph = props[kCGImagePropertyPixelHeight] as? Int,
          pw > 0, ph > 0, pw * ph <= 200_000_000 else { return nil }
    let opts: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: min(4000, max(pw, ph)),
        kCGImageSourceShouldCacheImmediately: true,
    ]
    return CGImageSourceCreateThumbnailAtIndex(isrc, 0, opts as CFDictionary)
}

// One PDF page on white, about 200 dpi, at most 4000 px on the long side.
func loadPdfPage(_ path: String, _ number: Int) -> CGImage? {
    guard let doc = CGPDFDocument(URL(fileURLWithPath: path) as CFURL), !doc.isEncrypted || doc.isUnlocked,
          number >= 1, let page = doc.page(at: number) else { return nil }
    let box = page.getBoxRect(.cropBox)
    let turned = page.rotationAngle % 180 != 0
    let pw = turned ? box.height : box.width, ph = turned ? box.width : box.height
    guard pw > 1, ph > 1, pw < 20000, ph < 20000 else { return nil }
    let scale = min(200.0 / 72.0, 4000.0 / max(pw, ph))
    let w = max(1, Int(pw * scale)), h = max(1, Int(ph * scale))
    guard let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
    ctx.setFillColor(red: 1, green: 1, blue: 1, alpha: 1)
    ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
    ctx.interpolationQuality = .high
    // getDrawingTransform never scales up, so: scale the canvas, then fit the page into the unscaled size.
    let fit = min(CGFloat(w) / pw, CGFloat(h) / ph)
    ctx.scaleBy(x: fit, y: fit)
    ctx.concatenate(page.getDrawingTransform(.cropBox, rect: CGRect(x: 0, y: 0, width: pw, height: ph), rotate: 0, preserveAspectRatio: true))
    ctx.drawPDFPage(page)
    return ctx.makeImage()
}

// phdeskai-ocr --pgm <image> <out.pgm>: writes the picture as 8-bit greyscale PGM for Tesseract (its image library is
// built without PNG/JPEG decoders).
if CommandLine.arguments.count == 4 && CommandLine.arguments[1] == "--pgm" {
    guard let img = loadPicture(CommandLine.arguments[2]) else {
        FileHandle.standardError.write("could not read the picture\n".data(using: .utf8)!)
        exit(1)
    }
    let w = img.width, h = img.height
    var px = [UInt8](repeating: 255, count: w * h)
    let ok = px.withUnsafeMutableBytes { buf -> Bool in
        guard let ctx = CGContext(data: buf.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w,
                                  space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return false }
        ctx.setFillColor(gray: 1, alpha: 1)
        ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
        ctx.interpolationQuality = .high
        ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
        return true
    }
    guard ok else { exit(1) }
    var out = Data("P5\n\(w) \(h)\n255\n".utf8)
    out.append(contentsOf: px)
    do { try out.write(to: URL(fileURLWithPath: CommandLine.arguments[3])) } catch { exit(1) }
    exit(0)
}
guard CommandLine.arguments.count == 2 else {
    FileHandle.standardError.write("usage: phdeskai-ocr <image> | phdeskai-ocr --pgm <image> <out.pgm>\n".data(using: .utf8)!)
    exit(2)
}
let url = URL(fileURLWithPath: CommandLine.arguments[1])
let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = true
request.automaticallyDetectsLanguage = true
guard let picture = loadPicture(CommandLine.arguments[1]) else {
    FileHandle.standardError.write("could not read the picture\n".data(using: .utf8)!)
    exit(1)
}
let handler = VNImageRequestHandler(cgImage: picture, options: [:])
_ = url
do {
    try handler.perform([request])
} catch {
    FileHandle.standardError.write("could not read the picture: \(error.localizedDescription)\n".data(using: .utf8)!)
    exit(1)
}
// Vision's origin is bottom-left: sort top to bottom, then left to right within a line.
let lines = (request.results ?? [])
    .compactMap { o -> (CGRect, String)? in o.topCandidates(1).first.map { (o.boundingBox, $0.string) } }
    .sorted { a, b in abs(a.0.midY - b.0.midY) > 0.01 ? a.0.midY > b.0.midY : a.0.minX < b.0.minX }
print(lines.map { $0.1 }.joined(separator: "\n"))
