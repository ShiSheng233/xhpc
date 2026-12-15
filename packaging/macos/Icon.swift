import AppKit

let folder = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)

func icon(pixels: Int) -> Data {
    let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
                                  bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                  colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    defer { NSGraphicsContext.restoreGraphicsState() }
    let context = NSGraphicsContext(bitmapImageRep: bitmap)!
    NSGraphicsContext.current = context
    let scale = CGFloat(pixels) / 1024
    context.cgContext.scaleBy(x: scale, y: scale)
    let background = NSBezierPath(roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824),
                                  xRadius: 186, yRadius: 186)
    NSGraphicsContext.saveGraphicsState()
    let shadow = NSShadow()
    shadow.shadowColor = .black.withAlphaComponent(0.25)
    shadow.shadowOffset = NSSize(width: 0, height: -12 * scale)
    shadow.shadowBlurRadius = 24 * scale
    shadow.set()
    NSColor.systemBlue.setFill()
    background.fill()
    NSGraphicsContext.restoreGraphicsState()
    NSGradient(starting: NSColor(srgbRed: 0.21, green: 0.69, blue: 1, alpha: 1),
               ending: NSColor(srgbRed: 0.01, green: 0.29, blue: 0.92, alpha: 1))!
        .draw(in: background, angle: -75)

    NSColor.white.setStroke()
    NSColor.white.setFill()
    for y: CGFloat in [322, 512, 702] {
        let bay = NSBezierPath(roundedRect: NSRect(x: 239, y: y - 72, width: 546, height: 144),
                               xRadius: 43, yRadius: 43)
        bay.lineWidth = 33
        bay.stroke()
        NSBezierPath(ovalIn: NSRect(x: 658, y: y - 25, width: 50, height: 50)).fill()
        NSBezierPath(roundedRect: NSRect(x: 309, y: y - 16, width: 186, height: 32),
                     xRadius: 16, yRadius: 16).fill()
    }
    context.flushGraphics()
    return bitmap.representation(using: .png, properties: [:])!
}

for size in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = "icon_\(size)x\(size)\(scale == 2 ? "@2x" : "").png"
        try icon(pixels: size * scale).write(to: folder.appendingPathComponent(name))
    }
}
