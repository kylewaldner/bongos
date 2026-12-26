/// The longest side of a screenshot when the caller gives none.
pub const DEFAULT_MAX_SIDE: u32 = 1568;
/// The smallest longest-side cap a caller can ask for.
pub const MIN_MAX_SIDE: u32 = 256;
/// The largest longest-side cap a caller can ask for.
pub const MAX_MAX_SIDE: u32 = 2576;

/// The size to scale a `width` by `height` image to so its longest side fits the cap. The cap
/// is clamped to the allowed range, the image is never enlarged and the aspect ratio is kept.
pub fn fit_to_cap(width: u32, height: u32, max_side: Option<u32>) -> (u32, u32) {
    let cap = u64::from(
        max_side
            .unwrap_or(DEFAULT_MAX_SIDE)
            .clamp(MIN_MAX_SIDE, MAX_MAX_SIDE),
    );
    let (w, h) = (u64::from(width), u64::from(height));
    let longest = w.max(h);
    if longest <= cap {
        return (width.max(1), height.max(1));
    }
    let scale = |side: u64| ((side * cap + longest / 2) / longest).max(1) as u32;
    (scale(w), scale(h))
}
