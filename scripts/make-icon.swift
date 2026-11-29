// Renders the oneCursor app icon at every macOS size and packs assets/AppIcon.icns.
// Visual language of the EdgeWrap playground: dark body, a laptop and a phone, the
// cyan BLE seam glowing between them, and a pointer crossing it with speed lines.
//
//   swift scripts/make-icon.swift            (run from the repo root)
import AppKit

let cyan = NSColor(srgbRed: 34 / 255, green: 211 / 255, blue: 238 / 255, alpha: 1)
let ink = NSColor(srgbRed: 11 / 255, green: 14 / 255, blue: 20 / 255, alpha: 1)

func render(_ px: Int) -> Data {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8, samplesPerPixel: 4,
        hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let cg = NSGraphicsContext.current!.cgContext
    let s = CGFloat(px) / 1024
    cg.scaleBy(x: s, y: s)

    // Body: macOS icon grid (824 pt rounded tile with a soft drop shadow).
    let body = NSBezierPath(roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824), xRadius: 185, yRadius: 185)
    cg.saveGState()
    cg.setShadow(offset: CGSize(width: 0, height: -14), blur: 30, color: NSColor.black.withAlphaComponent(0.45).cgColor)
    ink.setFill()
    body.fill()
    cg.restoreGState()
    NSGradient(starting: NSColor(srgbRed: 0.10, green: 0.125, blue: 0.19, alpha: 1), ending: ink)!.draw(in: body, angle: -90)
    body.addClip()

    // Seam bloom (soft elliptical cyan glow).
    cg.saveGState()
    cg.translateBy(x: 606, y: 500)
    cg.scaleBy(x: 0.5, y: 1)
    NSGradient(colors: [cyan.withAlphaComponent(0.55), cyan.withAlphaComponent(0.16), cyan.withAlphaComponent(0)])!
        .draw(fromCenter: .zero, radius: 0, toCenter: .zero, radius: 300, options: [])
    cg.restoreGState()

    // Laptop screen and phone outlines.
    let outline = NSColor.white.withAlphaComponent(0.24)
    for (rect, radius) in [(NSRect(x: 190, y: 330, width: 370, height: 300), CGFloat(30)),
                           (NSRect(x: 652, y: 300, width: 176, height: 380), CGFloat(40))] {
        let p = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)
        NSColor.white.withAlphaComponent(0.035).setFill()
        p.fill()
        outline.setStroke()
        p.lineWidth = 12
        p.stroke()
    }
    let base = NSBezierPath(roundedRect: NSRect(x: 160, y: 296, width: 430, height: 22), xRadius: 11, yRadius: 11)
    outline.setFill()
    base.fill()

    // The seam: bright filament, white core fading to cyan at both ends.
    cg.saveGState()
    cg.setLineWidth(14)
    cg.setLineCap(.round)
    cg.move(to: CGPoint(x: 606, y: 250))
    cg.addLine(to: CGPoint(x: 606, y: 750))
    cg.replacePathWithStrokedPath()
    cg.clip()
    NSGradient(colors: [cyan.withAlphaComponent(0), cyan, .white, cyan, cyan.withAlphaComponent(0)],
               atLocations: [0, 0.3, 0.5, 0.7, 1], colorSpace: .sRGB)!
        .draw(from: NSPoint(x: 606, y: 250), to: NSPoint(x: 606, y: 750), options: [])
    cg.restoreGState()

    // Speed lines trailing the pointer.
    for (i, y) in [CGFloat(585), 545, 505].enumerated() {
        let line = NSBezierPath()
        let len = CGFloat(150 - i * 30)
        line.move(to: NSPoint(x: 560 - len, y: y))
        line.line(to: NSPoint(x: 548, y: y))
        line.lineWidth = 12
        line.lineCapStyle = .round
        cyan.withAlphaComponent(0.85 - CGFloat(i) * 0.2).setStroke()
        line.stroke()
    }

    // Pointer arrow (same outline as the playground cursor), tip just past the seam.
    let pts: [(CGFloat, CGFloat)] = [(0, 0), (0, 16), (4.2, 12.2), (7.8, 19), (10.4, 17.6), (6.8, 10.8), (12, 10.8)]
    let k: CGFloat = 13.5
    let tip = NSPoint(x: 590, y: 640)
    let arrow = NSBezierPath()
    for (i, (x, y)) in pts.enumerated() {
        let p = NSPoint(x: tip.x + x * k, y: tip.y - y * k)
        if i == 0 { arrow.move(to: p) } else { arrow.line(to: p) }
    }
    arrow.close()
    arrow.lineJoinStyle = .round
    cg.saveGState()
    cg.setShadow(offset: .zero, blur: 46, color: cyan.withAlphaComponent(0.95).cgColor)
    NSColor.white.setFill()
    arrow.fill()
    cg.restoreGState()
    ink.setStroke()
    arrow.lineWidth = 16
    arrow.stroke()
    NSColor.white.setFill()
    arrow.fill()

    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

let fm = FileManager.default
let iconset = URL(fileURLWithPath: "target/AppIcon.iconset")
try? fm.removeItem(at: iconset)
try! fm.createDirectory(at: iconset, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    try! render(base).write(to: iconset.appendingPathComponent("icon_\(base)x\(base).png"))
    try! render(base * 2).write(to: iconset.appendingPathComponent("icon_\(base)x\(base)@2x.png"))
}
try! fm.createDirectory(atPath: "assets", withIntermediateDirectories: true)
try! render(1024).write(to: URL(fileURLWithPath: "assets/AppIcon-1024.png"))
let p = Process()
p.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
p.arguments = ["-c", "icns", iconset.path, "-o", "assets/AppIcon.icns"]
try! p.run()
p.waitUntilExit()
print(p.terminationStatus == 0 ? "wrote assets/AppIcon.icns" : "iconutil failed")
