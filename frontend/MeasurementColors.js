.pragma library

function blend(from, to, amount) {
    return Qt.rgba(from.r + (to.r - from.r) * amount,
                   from.g + (to.g - from.g) * amount,
                   from.b + (to.b - from.b) * amount, 1)
}

function linear(channel) {
    return channel <= 0.04045 ? channel / 12.92 : Math.pow((channel + 0.055) / 1.055, 2.4)
}

function luminance(color) {
    return 0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

function contrast(a, b) {
    return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05)
}

function readable(color, surface, fallback, minimum) {
    if (contrast(luminance(color), surface) >= minimum)
        return color

    if (contrast(luminance(fallback), surface) < minimum)
        fallback = contrast(0, surface) > contrast(1, surface) ? Qt.rgba(0, 0, 0, 1)
                                                             : Qt.rgba(1, 1, 1, 1)

    let low = 0
    let high = 1
    for (let step = 0; step < 8; ++step) {
        const mid = (low + high) / 2
        if (contrast(luminance(blend(color, fallback, mid)), surface) >= minimum)
            high = mid
        else
            low = mid
    }
    return blend(color, fallback, high)
}

function selectionSurface(base, accent) {
    return blend(base, accent, 0.24)
}

function healthSurface(base, health, selected) {
    let tint
    switch (health) {
    case "checking": tint = "#f4c450"; break
    case "connected": tint = "#43cf77"; break
    case "verification_failed": tint = "#ed6567"; break
    default: return base
    }
    const color = Qt.color(tint)
    return blend(base, color, selected ? 0.36 : 0.23)
}

function selectionText(foreground, background, fallback) {
    return readable(foreground, luminance(background), fallback, 4.5)
}

function measurement(value, isLatency, foreground, background) {
    if (typeof value !== "number" || !isFinite(value) || value < 0)
        return foreground

    // Display thresholds in ms and Mbps. The raw measurements and sort order stay intact.
    const poor = isLatency ? 400 : 2
    const fair = isLatency ? 150 : 20
    const good = isLatency ? 50 : 100
    const green = Qt.rgba(0.13, 0.68, 0.36, 1)
    const yellow = Qt.rgba(0.82, 0.61, 0.09, 1)
    const red = Qt.rgba(0.87, 0.29, 0.28, 1)
    const towardGood = (value - fair) / (good - fair)
    const color = towardGood >= 0
        ? blend(yellow, green, Math.min(1, towardGood))
        : blend(yellow, red, Math.min(1, (value - fair) / (poor - fair)))

    const surface = luminance(background)
    const minimum = Math.max(4.5, Math.min(7, contrast(luminance(foreground), surface)))
    return readable(color, surface, foreground, minimum)
}
