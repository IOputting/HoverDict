import Vision
import AppKit
import Foundation
import NaturalLanguage

let args = CommandLine.arguments
guard args.count >= 3 else { exit(1) }
let mode = args[1]
let path = args[2]
guard let img = NSImage(contentsOfFile: path),
      let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else { exit(1) }

let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = true
req.recognitionLanguages = ["en-US", "zh-Hans", "zh-Hant", "ja-JP", "ko-KR"]
if #available(macOS 13.0, *) {
    req.automaticallyDetectsLanguage = true
}
try? VNImageRequestHandler(cgImage: cg, options: [:]).perform([req])

if mode == "text" {
    let lines = (req.results ?? []).compactMap { $0.topCandidates(1).first?.string }
    print(lines.joined(separator: "\n"))
} else if mode == "lines" {
    let W = Double(cg.width)
    let H = Double(cg.height)
    for obs in (req.results ?? []) {
        guard let cand = obs.topCandidates(1).first else { continue }
        let s = cand.string.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.isEmpty { continue }
        let rect = obs.boundingBox
        let x = Int(rect.origin.x * W)
        let y = Int((1.0 - rect.origin.y - rect.size.height) * H)
        let w = Int(rect.size.width * W)
        let h = Int(rect.size.height * H)
        print("\(x)\t\(y)\t\(w)\t\(h)\t\(s)")
    }
} else if mode == "boxes" {
    let W = args.count >= 4 ? (Double(args[3]) ?? Double(cg.width)) : Double(cg.width)
    let H = args.count >= 5 ? (Double(args[4]) ?? Double(cg.height)) : Double(cg.height)
    let tokenizer = NLTokenizer(unit: .word)
    for obs in (req.results ?? []) {
        guard let cand = obs.topCandidates(1).first else { continue }
        let s = cand.string
        tokenizer.string = s
        var emitted = false
        tokenizer.enumerateTokens(in: s.startIndex..<s.endIndex) { range, _ in
            let token = s[range].trimmingCharacters(in: .whitespacesAndNewlines)
            if !token.isEmpty, let rect = try? cand.boundingBox(for: range)?.boundingBox {
                let x = Int(rect.origin.x * W)
                let y = Int((1.0 - rect.origin.y - rect.size.height) * H)
                let w = Int(rect.size.width * W)
                let h = Int(rect.size.height * H)
                print("\(x)\t\(y)\t\(w)\t\(h)\t\(token)")
                emitted = true
            }
            return true
        }
        if !emitted {
            var idx = s.startIndex
            while idx < s.endIndex {
                while idx < s.endIndex && s[idx].isWhitespace { idx = s.index(after: idx) }
                if idx >= s.endIndex { break }
                var end = idx
                while end < s.endIndex && !s[end].isWhitespace { end = s.index(after: end) }
                if let rect = try? cand.boundingBox(for: idx..<end)?.boundingBox {
                    let x = Int(rect.origin.x * W)
                    let y = Int((1.0 - rect.origin.y - rect.size.height) * H)
                    let w = Int(rect.size.width * W)
                    let h = Int(rect.size.height * H)
                    print("\(x)\t\(y)\t\(w)\t\(h)\t\(s[idx..<end])")
                }
                idx = end
            }
        }
    }
}
