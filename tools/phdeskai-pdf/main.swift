// phdeskai-pdf <in.html> <out.pdf>
// Renders a simple HTML file (headings, paragraphs, lists, tables, bold/italic, code) into a
// paginated A4 PDF with 20 mm margins and page numbers. Text shaping (including Bangla) is done
// by the system's text engine. Nothing remote is loaded: elements that fetch resources are
// removed and every URL-bearing attribute and CSS url()/@import is stripped before parsing.

import AppKit
import Foundation

func fail(_ msg: String, _ code: Int32 = 1) -> Never {
    FileHandle.standardError.write(("phdeskai-pdf: " + msg + "\n").data(using: .utf8)!)
    exit(code)
}

let args = CommandLine.arguments
if args.count != 3 { fail("usage: phdeskai-pdf <in.html> <out.pdf>", 2) }
let inPath = args[1]
let outPath = args[2]

let maxInput = 20 * 1024 * 1024
guard let raw = FileManager.default.contents(atPath: inPath) else { fail("cannot read \(inPath)") }
if raw.count > maxInput { fail("input is larger than 20 MB") }
guard var html = String(data: raw, encoding: .utf8) else { fail("input is not UTF-8 text") }

func replace(_ pattern: String, _ with: String, _ s: String) -> String {
    guard let re = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive, .dotMatchesLineSeparators]) else {
        fail("internal pattern error")
    }
    return re.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: with)
}

// Elements that can load or run anything: removed with their content where they have one.
for tag in ["script", "iframe", "object", "embed", "video", "audio", "svg", "math", "noscript", "template", "frameset", "applet"] {
    html = replace("<\(tag)\\b[^>]*>.*?</\(tag)\\s*>", "", html)
    html = replace("</?\(tag)\\b[^>]*>", "", html)
}
for tag in ["img", "image", "link", "meta", "base", "source", "track", "input", "frame", "picture", "form", "button"] {
    html = replace("</?\(tag)\\b[^>]*>", "", html)
}
// Attributes that carry URLs or code: src, href, srcset, background, poster, action, formaction,
// data, cite, longdesc, usemap, xlink:href, lowsrc, dynsrc, codebase, archive, ping, manifest, on*.
// Only markup is rewritten (tags and <style> blocks); text content is left as written.
let urlAttrs = "(?:src|href|srcset|background|poster|action|formaction|data|cite|longdesc|usemap|xlink:href|lowsrc|dynsrc|codebase|archive|ping|manifest|on[a-z]+)"

func defangCSS(_ s: String) -> String {
    var s = replace("url\\s*\\(", "nourl(", s)
    s = replace("@import", "@noimport", s)
    s = replace("image-set\\s*\\(", "noimageset(", s)
    s = replace("expression\\s*\\(", "noexpression(", s)
    return s
}

func cleanTag(_ tag: String) -> String {
    var t = replace("\\s\(urlAttrs)\\s*=\\s*(\"[^\"]*\"|'[^']*'|[^\\s>]*)", "", tag)
    t = replace("\\s\(urlAttrs)(?=[\\s/>])", "", t)
    return defangCSS(t)
}

func mapMatches(_ pattern: String, _ s: String, _ f: (String) -> String) -> String {
    guard let re = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive, .dotMatchesLineSeparators]) else {
        fail("internal pattern error")
    }
    let ns = s as NSString
    var out = ""
    var last = 0
    for m in re.matches(in: s, range: NSRange(location: 0, length: ns.length)) {
        out += ns.substring(with: NSRange(location: last, length: m.range.location - last))
        out += f(ns.substring(with: m.range))
        last = m.range.location + m.range.length
    }
    out += ns.substring(from: last)
    return out
}

html = mapMatches("<style\\b[^>]*>.*?</style\\s*>", html, defangCSS)
html = mapMatches("<[a-zA-Z][^>]*>", html, cleanTag)
// Anything that still names a resource inside a tag is refused rather than rendered.
var leftover = false
_ = mapMatches("<[a-zA-Z][^>]*>", html) { tag in
    if tag.range(of: "(?i)\\s(?:src|href|srcset)\\s*=", options: .regularExpression) != nil { leftover = true }
    return tag
}
if leftover { fail("refusing input with resource links") }

guard let data = html.data(using: .utf8) else { fail("cannot encode input") }
let opts: [NSAttributedString.DocumentReadingOptionKey: Any] = [
    .documentType: NSAttributedString.DocumentType.html,
    .characterEncoding: String.Encoding.utf8.rawValue,
    .timeout: 20.0,
]
guard let parsed = try? NSMutableAttributedString(data: data, options: opts, documentAttributes: nil) else {
    fail("could not parse the HTML")
}
// Drop any attachment (an image or file) that got through, and any link attribute.
let whole = NSRange(location: 0, length: parsed.length)
parsed.removeAttribute(.link, range: whole)
var attachRanges: [NSRange] = []
parsed.enumerateAttribute(.attachment, in: whole) { v, r, _ in if v != nil { attachRanges.append(r) } }
for r in attachRanges.reversed() { parsed.deleteCharacters(in: r) }
if parsed.length == 0 { parsed.append(NSAttributedString(string: " ")) }

// A4 in points, 20 mm margins.
let pageW: CGFloat = 595.2756
let pageH: CGFloat = 841.8898
let margin: CGFloat = 20.0 * 72.0 / 25.4
let bodyW = pageW - 2 * margin
let bodyH = pageH - 2 * margin

let storage = NSTextStorage(attributedString: parsed)
let layout = NSLayoutManager()
layout.allowsNonContiguousLayout = false
storage.addLayoutManager(layout)

var pages: [(NSTextContainer, NSRange)] = []
let maxPages = 5000
while pages.count < maxPages {
    let tc = NSTextContainer(size: CGSize(width: bodyW, height: bodyH))
    tc.lineFragmentPadding = 0
    layout.addTextContainer(tc)
    let range = layout.glyphRange(for: tc)
    if range.length == 0 {
        layout.removeTextContainer(at: layout.textContainers.count - 1)
        break
    }
    pages.append((tc, range))
    if NSMaxRange(range) >= layout.numberOfGlyphs { break }
}
if pages.isEmpty { fail("nothing to render") }
if pages.count >= maxPages { fail("document is longer than \(maxPages) pages") }
let laidOut = pages.last.map { NSMaxRange($0.1) } ?? 0
if laidOut < layout.numberOfGlyphs { fail("part of the document could not be laid out") }

let outURL = URL(fileURLWithPath: outPath)
var box = CGRect(x: 0, y: 0, width: pageW, height: pageH)
var info: [CFString: Any] = [kCGPDFContextCreator: "PhDeskAI"]
if let t = html.range(of: "(?is)<title>(.*?)</title>", options: .regularExpression) {
    let title = String(html[t]).replacingOccurrences(of: "(?is)</?title>", with: "", options: .regularExpression)
    let decoded = (try? NSAttributedString(data: Data(title.utf8), options: opts, documentAttributes: nil))?.string ?? title
    info[kCGPDFContextTitle] = decoded.trimmingCharacters(in: .whitespacesAndNewlines)
}
guard let ctx = CGContext(outURL as CFURL, mediaBox: &box, info as CFDictionary) else {
    fail("cannot create \(outPath)")
}

let footerAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 9),
    .foregroundColor: NSColor.gray,
]
let total = pages.count
for (i, (_, range)) in pages.enumerated() {
    ctx.beginPDFPage(nil)
    ctx.saveGState()
    ctx.translateBy(x: 0, y: pageH)
    ctx.scaleBy(x: 1, y: -1)
    let gc = NSGraphicsContext(cgContext: ctx, flipped: true)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = gc
    let origin = CGPoint(x: margin, y: margin)
    layout.drawBackground(forGlyphRange: range, at: origin)
    layout.drawGlyphs(forGlyphRange: range, at: origin)
    if total > 1 {
        let label = NSAttributedString(string: "\(i + 1) / \(total)", attributes: footerAttrs)
        let sz = label.size()
        label.draw(at: CGPoint(x: (pageW - sz.width) / 2, y: pageH - margin / 2 - sz.height / 2))
    }
    NSGraphicsContext.restoreGraphicsState()
    ctx.restoreGState()
    ctx.endPDFPage()
}
ctx.closePDF()
print("\(total)")
