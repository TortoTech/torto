import SwiftUI
import UIKit

struct ReadingCanvas: UIViewRepresentable {
    let frame: ReadingFrame
    let selection: SelectedText?
    let enabled: Bool
    let turn: (Bool, Bool, Bool) -> Void
    let scroll: (UInt64, Double, Float) -> Void
    let activate: (CGPoint) -> Void
    let select: (CGPoint, CGPoint) -> Void
    let splitSentences: (Bool, String) -> Void
    let chatOpen: Bool
    let focusHighlight: (Bool) -> Void
    let focusNote: (Bool) -> Void
    let focusChat: () -> Void
    let chatGaps: [ParagraphGap]
    let moving: (Bool) -> Void
    let turnMotion: ReaderModel.TurnMotion?
    let turnPending: Bool
    let neighbours: ReaderModel.Neighbours
    let beginHandle: () -> Void
    let moveHandle: (Bool, CGPoint, Float) -> Void

    func makeUIView(context: Context) -> Canvas { Canvas() }
    func updateUIView(_ view: Canvas, context: Context) {
        view.update(self)
    }

    final class Canvas: UIView, UIGestureRecognizerDelegate {
        private var input: ReadingCanvas?
        private var panOffset = CGPoint.zero
        private var threeFingerPeak = CGPoint.zero
        private var gestureFocusKey: String?
        private var sentenceSource: String?
        private var selectionStart = CGPoint.zero
        private var axis: Axis?
        private var dragActive = false
        private var handle: Bool?
        private var pointer = CGPoint.zero
        private var edgeTimer: Timer?
        private var pendingOffset: CGPoint?
        private var animation: Transition?
        private var ticker: CADisplayLink?
        private var phase: CGFloat = 0
        private var lastReportedMotion = false
        private var flingLink: CADisplayLink?
        private var flingVelocity: CGFloat = 0
        private var lastPanY: CGFloat = 0
        private var startedAtEnd = false
        private var stoppedFling = false

        private enum Axis { case horizontal, vertical }
        private struct Transition {
            let frame: ReadingFrame?
            let offset: CGPoint
            let forward: Bool
            let horizontal: Bool
            let crossfade: Bool
            let start: CFTimeInterval
            let duration: Double
        }
        private var accessibilityRows: [UIAccessibilityElement] = []

        init() {
            super.init(frame: .zero)
            isOpaque = true
            clipsToBounds = true
            contentMode = .redraw
            isAccessibilityElement = false
            let tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
            let twoTap = UITapGestureRecognizer(target: self, action: #selector(twoFingerTapped(_:)))
            twoTap.numberOfTouchesRequired = 2
            let press = UILongPressGestureRecognizer(target: self, action: #selector(pressed(_:)))
            let pan = UIPanGestureRecognizer(target: self, action: #selector(panned(_:)))
            let twoPan = UIPanGestureRecognizer(target: self, action: #selector(twoFingerPanned(_:)))
            twoPan.minimumNumberOfTouches = 2
            twoPan.maximumNumberOfTouches = 2
            let threePan = UIPanGestureRecognizer(target: self, action: #selector(threeFingerPanned(_:)))
            threePan.minimumNumberOfTouches = 3
            threePan.maximumNumberOfTouches = 3
            for gesture in [tap, twoTap, press, pan, twoPan, threePan] {
                gesture.delegate = self
                addGestureRecognizer(gesture)
            }
            tap.require(toFail: press)
            tap.require(toFail: twoTap)
            pan.maximumNumberOfTouches = 1
        }
        required init?(coder: NSCoder) { fatalError("Use init()") }

        func update(_ value: ReadingCanvas) {
            let previous = input
            let changed = previous?.frame.info != value.frame.info ||
                          previous?.frame.raster.id != value.frame.raster.id ||
                          previous?.frame.viewport != value.frame.viewport
            if previous?.frame.info.scrollContext != value.frame.info.scrollContext || !value.frame.info.vertical {
                if verticalTarget != nil { panOffset = .zero }
                verticalTarget = nil
                sentTarget = nil
            }
            input = value
            if flingLink != nil && (!value.enabled || previous?.frame.info.scrollContext != value.frame.info.scrollContext) {
                stopFling()
            }
            if let previous, let motion = value.turnMotion, motion != previous.turnMotion {
                let offset = pendingOffset ?? .zero
                pendingOffset = nil
                if motion.changed, !UIAccessibility.isReduceMotionEnabled {
                    let displacement = CGFloat(value.frame.info.scrollDistance - previous.frame.info.scrollDistance)
                    let crossfade = !motion.horizontal && motion.changedUnit
                    let start = motion.horizontal ? offset :
                        crossfade ? offset : CGPoint(x: 0, y: offset.y + displacement)
                    startAnimation(from: start, old: motion.horizontal || crossfade ? previous.frame : nil,
                                   forward: motion.forward, horizontal: motion.horizontal, crossfade: crossfade)
                } else { resetOffset(animated: !motion.changed) }
            } else if previous?.turnPending == true && !value.turnPending, pendingOffset != nil {
                pendingOffset = nil
                resetOffset(animated: true)
            } else if changed && !dragActive && handle == nil && pendingOffset == nil && animation == nil {
                panOffset = .zero
            }
            if changed, let requested = verticalTarget {
                let target = boundedTarget(requested, in: value.frame)
                if abs(target - value.frame.info.scrollDistance) < 0.01 && (sentTarget == requested || target != requested) {
                    verticalTarget = nil
                    sentTarget = nil
                    panOffset = .zero
                } else {
                    position(target, in: value.frame)
                }
            }
            let gapsChanged = previous?.chatGaps != value.chatGaps
            if changed || gapsChanged { setNeedsLayout() }
            if changed || gapsChanged || previous?.selection != value.selection || pendingOffset != nil || dragActive {
                setNeedsDisplay()
            }
        }

        private func startAnimation(from offset: CGPoint, old: ReadingFrame?, forward: Bool,
                                    horizontal: Bool, crossfade: Bool) {
            guard window != nil, !UIAccessibility.isReduceMotionEnabled else {
                stopAnimation()
                return
            }
            ticker?.invalidate()
            let width = CGFloat(input?.frame.viewport.width ?? 1)
            let remaining = horizontal ? 1 - min(1, abs(offset.x) / width) : 1
            let duration = horizontal ? max(0.045, 0.15 * Double(remaining)) :
                crossfade ? 0.15 : min(0.26, max(0.09, Double(abs(offset.y)) / 850))
            panOffset = .zero
            phase = 0
            animation = Transition(frame: old, offset: offset, forward: forward, horizontal: horizontal,
                                   crossfade: crossfade, start: CACurrentMediaTime(), duration: duration)
            let link = CADisplayLink(target: self, selector: #selector(animate(_:)))
            link.add(to: .main, forMode: .common)
            ticker = link
            setNeedsDisplay()
        }

        @objc private func animate(_ link: CADisplayLink) {
            guard let animation else { stopAnimation(); return }
            let t = max(0, min(1, (link.timestamp - animation.start) / animation.duration))
            phase = CGFloat(1 - pow(1 - t, 3))
            if t >= 1 { stopAnimation() }
            else { setNeedsDisplay() }
        }

        private func stopAnimation() {
            ticker?.invalidate()
            ticker = nil
            animation = nil
            phase = 0
            panOffset = .zero
            setNeedsDisplay()
        }

        private func resetOffset(animated: Bool) {
            if animated, panOffset != .zero {
                startAnimation(from: panOffset, old: nil, forward: false, horizontal: false, crossfade: false)
            } else { stopAnimation() }
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window == nil { stopAnimation(); stopEdgeScroll(); stopFling() }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            guard let input else { return }
            let viewport = input.frame.viewport
            let sx = bounds.width / CGFloat(viewport.width)
            let sy = bounds.height / CGFloat(viewport.height)
            accessibilityRows = input.frame.info.regions.compactMap { region in
                var rect = region.bounds.map(rectangle).reduce(CGRect.null) { $0.union($1) }
                    .applying(CGAffineTransform(scaleX: sx, y: sy))
                let offset = input.chatGaps.first.map { $0.top - $0.anchor } ?? 0
                let extra = input.chatGaps.filter { $0.anchor < rect.midY }.reduce(offset) { $0 + $1.height }
                let shift = input.frame.info.vertical ? panOffset.y * sy : 0
                rect = rect.offsetBy(dx: 0, dy: extra + shift).intersection(bounds)
                guard !rect.isEmpty, !rect.isNull, !region.text.isEmpty else { return nil }
                let element = UIAccessibilityElement(accessibilityContainer: self)
                element.accessibilityLabel = region.text
                element.accessibilityTraits = .staticText
                element.accessibilityFrameInContainerSpace = rect
                return element
            }
            accessibilityElements = accessibilityRows
        }

        override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
            guard let input, input.enabled else { return false }
            switch direction {
            case .down: input.turn(true, !input.frame.info.isScroll, false)
            case .up: input.turn(false, !input.frame.info.isScroll, false)
            case .left, .next: input.turn(true, true, true)
            case .right, .previous: input.turn(false, true, true)
            @unknown default: return false
            }
            UIAccessibility.post(notification: .pageScrolled, argument: nil)
            return true
        }

        override func draw(_ rect: CGRect) {
            guard let input, let ctx = UIGraphicsGetCurrentContext() else { return }
            let frame = input.frame
            let width = CGFloat(frame.viewport.width), height = CGFloat(frame.viewport.height)
            ctx.scaleBy(x: bounds.width / width, y: bounds.height / height)
            let viewport = CGRect(x: 0, y: 0, width: width, height: height)
            ctx.setFillColor(Self.color(frame.info.focusFadeColor | 0xff000000).cgColor)
            ctx.fill(viewport)

            if let first = input.chatGaps.first, animation == nil, !dragActive {
                // Reuse a single retained raster, clipping each run between inline cards.
                let ratio = height / max(bounds.height, 1)
                var start: CGFloat = 0
                var shift = (first.top - first.anchor) * ratio
                func drawRun(until end: CGFloat) {
                    guard end > start, start < height else { return }
                    ctx.saveGState()
                    ctx.clip(to: CGRect(x: 0, y: start, width: width, height: end - start))
                    paint(frame, offset: CGPoint(x: 0, y: shift), in: ctx)
                    ctx.restoreGState()
                }
                for gap in input.chatGaps {
                    drawRun(until: gap.top * ratio)
                    start = max(0, (gap.top + gap.height) * ratio)
                    shift += gap.height * ratio
                }
                drawRun(until: height)
                return
            }
            if let transition = animation {
                let sign: CGFloat = transition.forward ? -1 : 1
                if let old = transition.frame, transition.horizontal {
                    let x = transition.offset.x + (sign * width - transition.offset.x) * phase
                    paint(old, offset: CGPoint(x: x, y: 0), in: ctx)
                    paint(frame, offset: CGPoint(x: x - sign * width, y: 0), in: ctx)
                } else if let old = transition.frame, transition.crossfade {
                    let offset = transition.offset.y
                    paint(frame, offset: CGPoint(x: 0, y: -sign * 24 * (1 - phase)), in: ctx)
                    ctx.saveGState()
                    ctx.setAlpha(1 - phase)
                    paint(old, offset: CGPoint(x: 0, y: offset + sign * 24 * phase), in: ctx)
                    ctx.restoreGState()
                } else {
                    let offset = CGPoint(x: transition.offset.x * (1 - phase), y: transition.offset.y * (1 - phase))
                    paint(frame, offset: offset, in: ctx)
                }
                return
            }
            let x = panOffset.x
            if abs(x) > 0.01, let neighbour = x < 0 ? input.neighbours.next : input.neighbours.previous {
                paint(neighbour, offset: CGPoint(x: x + (x < 0 ? width : -width), y: 0), in: ctx)
            }
            paint(frame, offset: panOffset, selection: input.selection, in: ctx)
        }

        private func paint(_ frame: ReadingFrame, offset: CGPoint, selection: SelectedText? = nil, in ctx: CGContext) {
            let info = frame.info
            let width = CGFloat(frame.viewport.width), height = CGFloat(frame.viewport.height)
            let viewport = CGRect(x: 0, y: 0, width: width, height: height)
            ctx.saveGState()
            // Each page owns its screen-width column. In focus mode the strip
            // continues above and below the viewport while it moves vertically.
            ctx.clip(to: viewport.offsetBy(dx: offset.x, dy: 0))
            ctx.translateBy(x: offset.x, y: offset.y)
            func drawRaster() {
                if frame.raster.tiles.isEmpty {
                    UIImage(cgImage: frame.raster.image).draw(in: CGRect(x: 0, y: CGFloat(info.rasterTop),
                                                                       width: width, height: CGFloat(info.rasterHeight)))
                    return
                }
                let scale = CGFloat(frame.viewport.scale)
                var row = ((CGFloat(info.rasterTop) + offset.y) * scale).rounded()
                let clip = ctx.boundingBoxOfClipPath
                for tile in frame.raster.tiles {
                    let rows = CGFloat(tile.image.height)
                    let rect = CGRect(x: 0, y: row / scale - offset.y, width: width, height: rows / scale)
                    if clip.intersects(rect) { UIImage(cgImage: tile.image).draw(in: rect) }
                    row += rows
                }
            }
            let listPath = info.listBackdrop.map { card in
                let rect = CGRect(x: CGFloat(card.x), y: CGFloat(card.y),
                                  width: CGFloat(card.width), height: CGFloat(card.height))
                return UIBezierPath(roundedRect: rect, cornerRadius: CGFloat(card.radius)).cgPath
            }
            if info.transparentBackground {
                let paper = (info.focusFadeColor & 0x00FF_FFFF) | 0xFF00_0000
                ctx.setFillColor(Self.color(paper).cgColor)
                ctx.fill(viewport.insetBy(dx: -width, dy: -height))
                for fill in info.underlayFills {
                    ctx.setFillColor(Self.color(fill.color).cgColor)
                    let rect = CGRect(x: CGFloat(fill.x), y: CGFloat(fill.y), width: CGFloat(fill.width), height: CGFloat(fill.height))
                    if fill.radius > 0 {
                        let path = UIBezierPath(roundedRect: rect, cornerRadius: CGFloat(fill.radius))
                        ctx.addPath(path.cgPath)
                        ctx.fillPath()
                    } else {
                        ctx.fill(rect)
                    }
                }
                if let listPath, let card = info.listBackdrop {
                    ctx.setFillColor(Self.color(card.color).cgColor)
                    ctx.addPath(listPath)
                    ctx.fillPath()
                }
                if !info.marks.isEmpty {
                    ctx.setFillColor(Self.color(annotationHighlightColor()).cgColor)
                    ctx.beginPath()
                    for mark in info.marks { ctx.addRect(rectangle(mark)) }
                    ctx.fillPath(using: .winding)
                }
                if let selection {
                    ctx.setFillColor(Self.color(textSelectionColor()).cgColor)
                    ctx.beginPath()
                    for area in selection.bounds { ctx.addRect(rectangle(area)) }
                    ctx.fillPath(using: .winding)
                }
                drawRaster()
            } else {
                drawRaster()
                if !info.marks.isEmpty {
                    ctx.setFillColor(Self.color(annotationHighlightColor()).cgColor)
                    ctx.beginPath()
                    for mark in info.marks { ctx.addRect(rectangle(mark)) }
                    ctx.fillPath(using: .winding)
                }
            }
            if !info.thoughtMarks.isEmpty {
                ctx.saveGState()
                ctx.setStrokeColor(Self.color(thoughtUnderlineColor()).cgColor)
                ctx.setLineWidth(1)
                ctx.setLineDash(phase: 0, lengths: [3, 2])
                for mark in info.thoughtMarks {
                    let box = rectangle(mark)
                    ctx.move(to: CGPoint(x: box.minX, y: box.maxY))
                    ctx.addLine(to: CGPoint(x: box.maxX, y: box.maxY))
                }
                ctx.strokePath()
                ctx.restoreGState()
            }
            if !info.focusBounds.isEmpty {
                ctx.saveGState()
                for area in info.focusBounds {
                    ctx.addRect(viewport.insetBy(dx: -width, dy: -height))
                    ctx.addRect(rectangle(area).insetBy(dx: -8, dy: -2))
                    ctx.clip(using: .evenOdd)
                }
                // Keep the card uniform while dimming only the inactive ink.
                let area = viewport.insetBy(dx: -width, dy: -height)
                if let listPath, let card = info.listBackdrop {
                    let fade = (card.color & 0x00FF_FFFF) | (info.focusFadeColor & 0xFF00_0000)
                    ctx.setFillColor(Self.color(fade).cgColor)
                    ctx.addPath(listPath)
                    ctx.fillPath()
                    ctx.addRect(area)
                    ctx.addPath(listPath)
                    ctx.clip(using: .evenOdd)
                }
                ctx.setFillColor(Self.color(info.focusFadeColor).cgColor)
                ctx.fill(area)
                ctx.restoreGState()
            }
            if let selection {
                if !info.transparentBackground {
                    ctx.setFillColor(Self.color(textSelectionColor()).cgColor)
                    ctx.beginPath()
                    for area in selection.bounds { ctx.addRect(rectangle(area)) }
                    ctx.fillPath(using: .winding)
                }
                ctx.setFillColor(Self.color(textSelectionHandleColor()).cgColor)
                for point in handlePoints(selection) {
                    ctx.fillEllipse(in: CGRect(x: point.x - 6, y: point.y - 4, width: 12, height: 12))
                }
            }
            ctx.restoreGState()
        }

        private func handlePoints(_ selection: SelectedText) -> [CGPoint] {
            guard let first = selection.bounds.first, let last = selection.bounds.last else { return [] }
            return [CGPoint(x: CGFloat(first.x), y: CGFloat(first.y + first.height)),
                    CGPoint(x: CGFloat(last.x + last.width), y: CGFloat(last.y + last.height))]
        }

        private func hitHandle(_ point: CGPoint) -> Bool? {
            guard let selection = input?.selection else { return nil }
            let points = handlePoints(selection)
            guard let index = points.indices.min(by: {
                hypot(points[$0].x - point.x, points[$0].y - point.y) <
                hypot(points[$1].x - point.x, points[$1].y - point.y)
            }), hypot(points[index].x - point.x, points[index].y - point.y) <= 22 else { return nil }
            return index == 0
        }

        private func reportMotion() {
            let motion = dragActive || handle != nil || selecting || flingLink != nil
            if motion != lastReportedMotion { lastReportedMotion = motion; input?.moving(motion) }
        }

        private var verticalTarget: Double?
        private var sentTarget: Double?
        private var sentAt: CFTimeInterval = 0

        private func boundedTarget(_ target: Double, in frame: ReadingFrame) -> Double {
            min(frame.info.scrollMax ?? .infinity, max(frame.info.scrollMin ?? -.infinity, target))
        }

        // Keep the finger and inertia independent of the worker. Never show
        // unpainted rows if the requested position outruns the strip.
        private func position(_ target: Double, in frame: ReadingFrame) {
            verticalTarget = target
            let info = frame.info
            let top = info.scrollDistance + Double(info.rasterTop)
            let last = max(top, top + Double(info.rasterHeight) - Double(frame.viewport.height))
            panOffset.y = CGFloat(info.scrollDistance - min(last, max(top, target)))
            if UIAccessibility.isVoiceOverRunning { setNeedsLayout() }
            setNeedsDisplay()
        }

        private func moveVertical(_ delta: CGFloat, speed: CGFloat) {
            guard let frame = input?.frame else { return }
            let distance = frame.info.scrollDistance
            let height = Double(frame.viewport.height)
            let desired = (verticalTarget ?? distance) + Double(delta)
            let target = boundedTarget(min(distance + 1.5 * height, max(distance - 1.5 * height, desired)), in: frame)
            position(target, in: frame)
            if abs(target - (sentTarget ?? distance)) >= 0.10 * height || CACurrentMediaTime() - sentAt >= 0.05 {
                flushVertical(speed)
            }
        }

        private func flushVertical(_ speed: CGFloat = 0) {
            guard let input, let target = verticalTarget else { return }
            if target == (sentTarget ?? input.frame.info.scrollDistance) {
                if sentTarget == nil { verticalTarget = nil }
                return
            }
            sentTarget = target
            sentAt = CACurrentMediaTime()
            input.scroll(input.frame.info.scrollContext, target, Float(speed))
        }

        private func stopFling() {
            flushVertical()
            guard let link = flingLink else { return }
            link.invalidate()
            flingLink = nil
            reportMotion()
        }

        private func fling(_ speed: CGFloat) {
            guard abs(speed) > 60, !UIAccessibility.isReduceMotionEnabled else { return }
            flingVelocity = speed
            let link = CADisplayLink(target: self, selector: #selector(flingTick(_:)))
            flingLink = link
            link.add(to: .main, forMode: .common)
        }

        @objc private func flingTick(_ link: CADisplayLink) {
            guard let input, input.enabled, input.frame.info.vertical, window != nil,
                  window?.windowScene?.activationState == .foregroundActive,
                  abs(flingVelocity) > 12
            else { stopFling(); return }
            let dt = min(0.05, link.targetTimestamp - link.timestamp)
            moveVertical(flingVelocity * dt, speed: flingVelocity)
            let edge = flingVelocity > 0 ? input.frame.info.scrollMax : input.frame.info.scrollMin
            if let edge, (verticalTarget ?? input.frame.info.scrollDistance) == edge { stopFling(); return }
            flingVelocity *= pow(UIScrollView.DecelerationRate.normal.rawValue, 1000 * dt)
        }

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
            stoppedFling = flingLink != nil
            stopFling()
            super.touchesBegan(touches, with: event)
        }

        private var selecting = false

        override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
            guard let input else { return false }
            if input.chatOpen { return gestureRecognizer is UITapGestureRecognizer }
            return input.enabled || (input.turnPending && gestureRecognizer is UIPanGestureRecognizer)
        }
        private func location(_ gesture: UIGestureRecognizer) -> CGPoint {
            guard let viewport = input?.frame.viewport, bounds.width > 0, bounds.height > 0 else { return .zero }
            var point = gesture.location(in: self)
            // Gesture locations and accessibility frames use inverse transforms.
            if let gaps = input?.chatGaps, let first = gaps.first {
                let y = point.y
                point.y -= first.top - first.anchor
                for gap in gaps where y > gap.top { point.y -= min(y - gap.top, gap.height) }
            }
            return CGPoint(x: point.x * CGFloat(viewport.width) / bounds.width,
                           y: point.y * CGFloat(viewport.height) / bounds.height - (input?.frame.info.vertical == true ? panOffset.y : 0))
        }
        @objc private func tapped(_ gesture: UITapGestureRecognizer) {
            if stoppedFling { return }
            if let input, input.chatOpen { input.focusChat(); return }
            if input?.enabled == true { input?.activate(location(gesture)) }
        }
        @objc private func pressed(_ gesture: UILongPressGestureRecognizer) {
            guard let input else { return }
            switch gesture.state {
            case .began where input.enabled:
                stopAnimation()
                selecting = true
                selectionStart = location(gesture)
                reportMotion()
                input.select(selectionStart, selectionStart)
            case .changed where selecting:
                input.select(selectionStart, location(gesture))
            case .ended, .cancelled, .failed:
                if selecting, gesture.state == .ended { input.select(selectionStart, location(gesture)) }
                selecting = false
                reportMotion()
            default: break
            }
        }
        @objc private func twoFingerTapped(_ gesture: UITapGestureRecognizer) {
            guard gesture.state == .ended, let input else { return }
            if input.chatOpen { input.focusChat(); return }
            if input.enabled && input.frame.info.isFocus { input.focusChat() }
        }
        @objc private func twoFingerPanned(_ gesture: UIPanGestureRecognizer) {
            guard let input, input.enabled, input.frame.info.isFocus else { sentenceSource = nil; return }
            if gesture.state == .began {
                sentenceSource = input.frame.info.controls.first { $0.kind == "sentences" }?.source
            }
            guard gesture.state == .ended else { return }
            defer { sentenceSource = nil }
            let delta = gesture.translation(in: self)
            let ax = abs(delta.x), ay = abs(delta.y)
            if ax >= 36, ax > ay * 1.2 {
                input.focusHighlight(delta.x > 0)
            } else if ay >= 36, ay > ax * 1.2, let sentenceSource {
                input.splitSentences(delta.y > 0, sentenceSource)
            }
        }
        @objc private func threeFingerPanned(_ gesture: UIPanGestureRecognizer) {
            guard let input, input.enabled, input.frame.info.isFocus else { return }
            if gesture.state == .began {
                threeFingerPeak = .zero
                gestureFocusKey = input.frame.info.focusChatKey
            }
            let delta = gesture.translation(in: self)
            if abs(delta.x) > abs(threeFingerPeak.x) { threeFingerPeak = delta }
            guard gesture.state == .ended, let key = gestureFocusKey, key == input.frame.info.focusChatKey else { return }
            let ax = abs(threeFingerPeak.x)
            if ax >= 24, ax > abs(threeFingerPeak.y) * 1.15 {
                input.focusNote(threeFingerPeak.x > 0)
            }
        }
        @objc private func panned(_ gesture: UIPanGestureRecognizer) {
            guard let input, bounds.width > 0, bounds.height > 0 else { return }
            let motion = gesture.translation(in: self)
            let speed = gesture.velocity(in: self)
            let f = input.frame
            switch gesture.state {
            case .began:
                let current = location(gesture)
                let origin = CGPoint(x: current.x - motion.x * CGFloat(f.viewport.width) / bounds.width,
                                     y: current.y - motion.y * CGFloat(f.viewport.height) / bounds.height)
                if input.enabled, let hit = hitHandle(origin) {
                    handle = hit
                    input.beginHandle()
                    moveHandle(current)
                } else {
                    if !input.turnPending && verticalTarget == nil { stopAnimation() }
                    axis = nil
                    lastPanY = 0
                    startedAtEnd = f.info.atScrollEnd
                    dragActive = true
                }
                reportMotion()
            case .changed:
                if handle != nil { moveHandle(location(gesture)); return }
                guard dragActive else { return }
                if axis == nil, hypot(motion.x, motion.y) > 5 {
                    axis = abs(motion.x) > abs(motion.y) ? .horizontal : .vertical
                }
                guard let axis, !input.turnPending else { return }
                if f.info.vertical {
                    if axis == .vertical {
                        let delta = (lastPanY - motion.y) * CGFloat(f.viewport.height) / bounds.height
                        lastPanY = motion.y
                        moveVertical(delta, speed: -speed.y * CGFloat(f.viewport.height) / bounds.height)
                    }
                    return
                }
                if axis == .horizontal {
                    let width = CGFloat(f.viewport.width)
                    let dx = motion.x / bounds.width * width
                    let preview = dx < 0 ? input.neighbours.next : input.neighbours.previous
                    let offset = preview == nil ? CGFloat(pageTurnResistedOffset(distance: Float(dx), width: Float(width))) : dx
                    panOffset = CGPoint(x: min(width, max(-width, offset)), y: 0)
                } else if f.info.isScroll {
                    let dy = motion.y * CGFloat(f.viewport.height) / bounds.height
                    let low = min(0, CGFloat(f.viewport.height) - CGFloat(f.info.rasterTop + f.info.rasterHeight))
                    let high = max(0, -CGFloat(f.info.rasterTop))
                    let target = dy < 0 ? f.info.nextFocus : f.info.previousFocus
                    let cap = min(64, CGFloat(abs(target?.delta ?? 256)) * 0.25)
                    let stop = CGFloat(abs(target?.delta ?? 0))
                    let length = abs(dy)
                    let resisted = length <= stop ? length : stop + cap * (1 - exp(-(length - stop) / max(1, cap)))
                    panOffset = CGPoint(x: 0, y: min(high, max(low, dy < 0 ? -resisted : resisted)))
                }
                setNeedsDisplay()
            case .ended, .cancelled, .failed:
                if handle != nil {
                    if gesture.state == .ended { moveHandle(location(gesture)) }
                    handle = nil; stopEdgeScroll(); reportMotion()
                    return
                }
                let horizontal = (axis ?? (abs(motion.x) > abs(motion.y) ? .horizontal : .vertical)) == .horizontal
                axis = nil
                dragActive = false
                defer { reportMotion() }
                if f.info.vertical {
                    flushVertical()
                    if gesture.state != .ended { return }
                }
                guard gesture.state == .ended, input.enabled || input.turnPending else {
                    if !input.turnPending { resetOffset(animated: true) }
                    return
                }
                if f.info.vertical {
                    guard !horizontal else { return }
                    if startedAtEnd && f.info.atScrollEnd && motion.y < -64 {
                        input.turn(true, false, false)
                    } else {
                        fling(-speed.y * CGFloat(f.viewport.height) / bounds.height)
                    }
                    return
                }
                guard horizontal || f.info.isScroll else { return }
                let forward = horizontal ? motion.x < 0 : motion.y < 0
                let target = forward ? f.info.nextFocus : f.info.previousFocus
                let alternate = forward ? f.info.previousFocus : f.info.nextFocus
                let verticalThreshold = (target ?? alternate).map { min(36, max(8, CGFloat(abs($0.delta)) * 0.5)) } ?? 16
                let commit = horizontal ? pageTurnCommit(distance: Float(motion.x), width: Float(bounds.width), velocity: Float(speed.x)) :
                    (abs(motion.y) >= verticalThreshold || abs(speed.y) >= 500) && (abs(speed.y) < 500 || (speed.y < 0) == forward)
                if commit {
                    if !input.turnPending { pendingOffset = panOffset }
                    input.turn(forward, horizontal && f.info.isScroll, horizontal)
                } else if !input.turnPending { resetOffset(animated: true) }
            default: break
            }
        }

        private func moveHandle(_ point: CGPoint) {
            guard let input, let handle else { return }
            pointer = point
            input.moveHandle(handle, point, 0)
            let edge = point.y < 56 || point.y > CGFloat(input.frame.viewport.height) - 56
            if edge && input.frame.info.isScroll, edgeTimer == nil {
                let timer = Timer(timeInterval: 0.04, target: self, selector: #selector(scrollEdge), userInfo: nil, repeats: true)
                RunLoop.main.add(timer, forMode: .common)
                edgeTimer = timer
            } else if !edge { stopEdgeScroll() }
        }

        @objc private func scrollEdge() {
            guard let input, let handle, window != nil else { stopEdgeScroll(); return }
            input.moveHandle(handle, pointer, pointer.y < 56 ? -12 : 12)
        }

        private func stopEdgeScroll() { edgeTimer?.invalidate(); edgeTimer = nil }

        private func rectangle(_ r: Rect) -> CGRect {
            CGRect(x: CGFloat(r.x), y: CGFloat(r.y), width: CGFloat(r.width), height: CGFloat(r.height))
        }
        private static func color(_ rgba: UInt32) -> UIColor {
            UIColor(red: CGFloat((rgba >> 16) & 255) / 255,
                    green: CGFloat((rgba >> 8) & 255) / 255, blue: CGFloat(rgba & 255) / 255,
                    alpha: CGFloat(rgba >> 24) / 255)
        }
    }
}
