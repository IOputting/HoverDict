import Vision
import AppKit
import Foundation
import NaturalLanguage

let args = CommandLine.arguments
guard args.count >= 3 else { exit(1) }
let mode = args[1]
let path = args[2]
// AppKit desktop coordinates have their origin at the lower left of the primary screen.
final class SelectionPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 { exit(0) }
    }
}
final class SelectionView: NSView {
    var start: NSPoint?
    var selection = NSRect.zero
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func resetCursorRects() { addCursorRect(bounds, cursor: .crosshair) }
    override func mouseDown(with event: NSEvent) { start = event.locationInWindow }
    override func rightMouseDown(with event: NSEvent) { exit(0) }
    override func mouseDragged(with event: NSEvent) {
        guard let p = start else { return }
        let q = event.locationInWindow
        selection = NSIntersectionRect(bounds, NSRect(x: min(p.x,q.x), y: min(p.y,q.y),
            width: abs(p.x-q.x), height: abs(p.y-q.y)))
        needsDisplay = true
    }
    override func draw(_ dirtyRect: NSRect) {
        NSColor.black.withAlphaComponent(0.16).setFill()
        bounds.fill(using: .copy)
        NSColor.clear.setFill()
        selection.fill(using: .copy)
        NSColor.systemBlue.setStroke()
        NSBezierPath(rect: selection).stroke()
    }
    override func mouseUp(with event: NSEvent) {
        mouseDragged(with: event)
        guard selection.width >= 2, selection.height >= 2, let win = window,
              let primary = NSScreen.screens.first else { exit(0) }
        let r = win.convertToScreen(selection).integral
        print(Int(r.minX), Int(primary.frame.maxY - r.maxY), Int(r.width), Int(r.height))
        exit(0)
    }
}
if mode == "select" {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    var panels: [NSPanel] = []
    for screen in NSScreen.screens {
        let panel = SelectionPanel(contentRect: screen.frame, styleMask: .borderless,
            backing: .buffered, defer: false)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.level = .screenSaver
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.contentView = SelectionView(frame: NSRect(origin: .zero, size: screen.frame.size))
        panels.append(panel)
        panel.makeKeyAndOrderFront(nil)
    }
    guard !panels.isEmpty else { exit(4) }
    if #available(macOS 14, *) { app.activate() } else { app.activate(ignoringOtherApps: true) }
    withExtendedLifetime(panels) { app.run() }
    exit(0)
}

guard let img = NSImage(contentsOfFile: path),
      let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else { exit(2) }

let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = true
req.recognitionLanguages = ["en-US", "zh-Hans", "zh-Hant", "ja-JP", "ko-KR"]
if #available(macOS 13.0, *) {
    req.automaticallyDetectsLanguage = true
}
do { try VNImageRequestHandler(cgImage: cg, options: [:]).perform([req]) } catch { exit(3) }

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
