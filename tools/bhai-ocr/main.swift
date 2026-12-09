// bhai-ocr <image>: prints the text macOS's own text recognition (Vision) finds in a picture, top to bottom.
// BHAI uses it so a local model that cannot see pictures still gets the words in a screenshot. Offline.
import Foundation
import Vision

guard CommandLine.arguments.count == 2 else {
    FileHandle.standardError.write("usage: bhai-ocr <image>\n".data(using: .utf8)!)
    exit(2)
}
let url = URL(fileURLWithPath: CommandLine.arguments[1])
let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = true
request.automaticallyDetectsLanguage = true
let handler = VNImageRequestHandler(url: url, options: [:])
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
