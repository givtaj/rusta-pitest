// Prints the words in a picture of the screen, or says where one of them is, and clicks there if asked to.
//   words PICTURE [WORDS [click]]
import CoreGraphics
import Foundation
import Vision

let arguments = CommandLine.arguments
let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = false
try VNImageRequestHandler(url: URL(fileURLWithPath: arguments[1])).perform([request])
let lines = (request.results ?? []).compactMap { $0.topCandidates(1).first }
if arguments.count < 3 {
    lines.forEach { print($0.string) }
    exit(0)
}
let words = arguments[2]
for line in lines.reversed() {
    guard let range = line.string.range(of: words), let box = try line.boundingBox(for: range)?.boundingBox else { continue }
    let screen = CGDisplayBounds(CGMainDisplayID())
    var point = CGPoint(x: box.midX * screen.width, y: (1 - box.midY) * screen.height)
    // Two buttons side by side can come as one line, as in "CancelAllow". Then the last word stands at the line's right end.
    if line.string != words, line.string.hasSuffix(words), let whole = try line.boundingBox(for: line.string.startIndex..<line.string.endIndex)?.boundingBox {
        point.x = whole.maxX * screen.width - whole.height * screen.height
    }
    print("\(words): at \(Int(point.x)), \(Int(point.y)) of \(Int(screen.width)), \(Int(screen.height))")
    if arguments.last == "click" {
        for type in [CGEventType.mouseMoved, .leftMouseDown, .leftMouseUp] {
            CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: .left)?.post(tap: .cghidEventTap)
            usleep(200_000)
        }
        print("clicked: \(words)")
    }
    exit(0)
}
print("NOT ON THE SCREEN: \(words)")
exit(1)
