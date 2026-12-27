//! The pixel-format ladder: which input layouts `encode` offers an
//! encoder, in which order.
//!
//! The rule (README, *Pixel-format ladder*): colour-model distance
//! first — the source's own model, then the other additive colour
//! model (RGB ↔ YCbCr), then CMYK, grey last (a grey source walks
//! grey → RGB → YCbCr → CMYK); within a model the source's bit tier
//! first, the source's transparency kept (an alpha layout whose
//! samples are all opaque prefers the opaque layout of the same model,
//! ahead of itself), YCbCr rungs at or below the source by decreasing
//! chroma fidelity, then above it closest first, packed before planar.
//! An encoder that declares its accepted layouts
//! (`CodecCapabilities::accepted_pixel_formats`) gets exactly those,
//! in that order; one that declares nothing gets the fixed rung list
//! below, ordered the same way.

use oxideav_core::PixelFormat;
use oxideav_pixfmt::{supports, supports_direct};

/// The packed RGB labels core 0.1.41 added (16-bit words, padded 32-bit
/// orders). A pixfmt release older than those labels has no descriptor
/// for them and must not be asked to plan a route through one (its
/// planner describes both ends first); [`pixfmt_describes`] probes it
/// through the one query that does not.
const LATE_LABELS: &[PixelFormat] = &[
    PixelFormat::Rgb555Le,
    PixelFormat::Rgb555Be,
    PixelFormat::Bgr555Le,
    PixelFormat::Bgr555Be,
    PixelFormat::Rgb565Le,
    PixelFormat::Rgb565Be,
    PixelFormat::Bgr565Le,
    PixelFormat::Bgr565Be,
    PixelFormat::Rgbx,
    PixelFormat::Bgrx,
    PixelFormat::Xrgb,
    PixelFormat::Xbgr,
];

/// True when the linked `oxideav-pixfmt` converts `f` at all. Every
/// layout pixfmt has carried since before core 0.1.41 qualifies; one of
/// the later packed RGB labels qualifies when pixfmt has a direct step
/// between it and `Rgba` (its packed-RGB hub) — a table lookup that
/// never describes an unknown layout. The gateway asks this before any
/// other pixfmt query involving `f`, so an older pixfmt answers "not
/// reachable" instead of tripping over a layout it predates.
pub(crate) fn pixfmt_describes(f: PixelFormat) -> bool {
    !LATE_LABELS.contains(&f)
        || supports_direct(f, PixelFormat::Rgba)
        || supports_direct(PixelFormat::Rgba, f)
}

/// `oxideav_pixfmt::supports` behind the [`pixfmt_describes`] guard.
pub(crate) fn reachable(src: PixelFormat, dst: PixelFormat) -> bool {
    src == dst || (pixfmt_describes(src) && pixfmt_describes(dst) && supports(src, dst))
}

/// Colour model of a layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Rgb,
    Yuv,
    Cmyk,
    Gray,
}

/// A layout's label (its `Debug` name) on the stack: the ladder reads
/// the bit tier and the grey families off the label and orders ties by
/// it, once per candidate of every encode — no heap string for that.
/// Zero-padded, so two labels compare as their strings do.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Label {
    bytes: [u8; Label::CAP],
}

impl Label {
    /// Longer than any layout label (the longest are under 20 bytes);
    /// a longer one would be cut here.
    const CAP: usize = 40;

    fn of(f: PixelFormat) -> Self {
        struct Sink(Label, usize);
        impl std::fmt::Write for Sink {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                let room = Label::CAP - self.1;
                let n = s.len().min(room);
                self.0.bytes[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
                self.1 += n;
                Ok(())
            }
        }
        let mut sink = Sink(
            Label {
                bytes: [0; Label::CAP],
            },
            0,
        );
        // The sink never fails.
        let _ = std::fmt::Write::write_fmt(&mut sink, format_args!("{f:?}"));
        sink.0
    }

    fn as_bytes(&self) -> &[u8] {
        let len = self.bytes.iter().position(|b| *b == 0).unwrap_or(Self::CAP);
        &self.bytes[..len]
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.as_bytes().starts_with(prefix.as_bytes())
    }

    fn ends_with(&self, suffix: &str) -> bool {
        self.as_bytes().ends_with(suffix.as_bytes())
    }

    fn contains(&self, needle: &str) -> bool {
        self.as_bytes()
            .windows(needle.len())
            .any(|w| w == needle.as_bytes())
    }
}

fn family(f: PixelFormat) -> Family {
    if matches!(f, PixelFormat::Cmyk | PixelFormat::CmykInverted) {
        return Family::Cmyk;
    }
    if f.chroma_subsampling().is_some() {
        return Family::Yuv;
    }
    let name = Label::of(f);
    if name.starts_with("Gray") || name.starts_with("Mono") || name.starts_with("Ya") {
        Family::Gray
    } else {
        Family::Rgb
    }
}

/// Colour-model distance from a source model to a candidate's: the
/// source's own model is 0; the additive models are each other's
/// nearest neighbour; CMYK is reachable from RGB / YCbCr only after
/// both (a four-ink layout for a three-channel picture is a last
/// resort, never a tie-breaker on channel count); grey is last for
/// every colour source, and a grey source walks RGB (exact for grey)
/// before YCbCr before CMYK.
fn model_distance(src: Family, f: Family) -> u8 {
    use Family::*;
    if src == f {
        return 0;
    }
    match (src, f) {
        (Rgb, Yuv) | (Yuv, Rgb) | (Cmyk, Rgb) | (Gray, Rgb) => 1,
        (Rgb, Cmyk) | (Yuv, Cmyk) | (Cmyk, Yuv) | (Gray, Yuv) => 2,
        (_, Gray) | (Gray, Cmyk) => 3,
        _ => 3,
    }
}

/// More than eight bits per sample (integer deep tiers and float).
pub(crate) fn is_deep(f: PixelFormat) -> bool {
    if f.is_float() {
        return true;
    }
    let name = Label::of(f);
    ["10Le", "12Le", "14Le", "16Le", "48Le", "64Le"]
        .iter()
        .any(|t| name.ends_with(t))
}

/// Sample precision tier: `0` for the 15-bit RGB words (`Rgb555*` /
/// `Bgr555*`, five bits a channel), `1` for the 16-bit ones (`Rgb565*` /
/// `Bgr565*`, six bits of green), `2` for eight bits per sample, `3`
/// for deeper integer and float layouts. Within a colour model the
/// source's tier comes first, then the wider tiers closest first (a
/// widening is exact), then the narrower ones closest first — a 24-bit
/// picture is never offered a 16-bit word ahead of a 48-bit layout, a
/// `Rgb565` picture reaches an 8-bit layout before a `Rgb555` one.
fn precision(f: PixelFormat) -> u8 {
    if is_deep(f) {
        return 3;
    }
    let name = Label::of(f);
    if name.contains("555") {
        0
    } else if name.contains("565") {
        1
    } else {
        2
    }
}

/// Chroma fidelity of a YUV layout: 4:4:4 = 3, 4:2:2 / 4:4:0 = 2,
/// 4:2:0 = 1, 4:1:1 = 0. Non-YUV layouts rank as full colour (3).
fn fidelity(f: PixelFormat) -> u8 {
    match f.chroma_subsampling() {
        None | Some((0, 0)) => 3,
        Some((1, 0)) | Some((0, 1)) => 2,
        Some((1, 1)) => 1,
        _ => 0,
    }
}

/// Rungs offered to an encoder that declares no accepted layouts.
/// Order is irrelevant here: [`ladder`] sorts them for the source.
const RUNGS: &[PixelFormat] = &[
    PixelFormat::Rgba,
    PixelFormat::Rgb24,
    PixelFormat::Rgba64Le,
    PixelFormat::Rgb48Le,
    PixelFormat::Yuva444P,
    PixelFormat::Yuva420P,
    PixelFormat::Yuv444P,
    PixelFormat::Yuv422P,
    PixelFormat::Yuv420P,
    PixelFormat::Yuv444P10Le,
    PixelFormat::Yuv420P10Le,
    PixelFormat::Yuv444P16Le,
    PixelFormat::Ya8,
    PixelFormat::Gray8,
    PixelFormat::Gray16Le,
];

/// Sort key of a candidate layout `f` for a source `src`
/// (`transparent`: the source carries transparency — an alpha sample
/// below full, or a palette entry that is not opaque): lower first.
fn rank(
    src: PixelFormat,
    transparent: bool,
    f: PixelFormat,
) -> (u8, u8, u8, u8, u8, u8, u8, Label) {
    // Colour model: distance from the source's, doubled to leave room
    // for a palette rung — quantising to 256 entries loses more than
    // any model change, so `Pal8` ranks after CMYK and before grey for
    // every source that is not itself indexed.
    let fam = if f.is_palette() && f != src {
        5
    } else {
        2 * model_distance(family(src), family(f))
    };
    // Tier: the source's own bit tier first, then wider tiers (a
    // lossless widening, closest first), then narrower ones.
    let (st, ct) = (precision(src), precision(f));
    let tier = if ct >= st { ct - st } else { 2 + (st - ct) };
    // Fidelity: at or below the source by decreasing fidelity, then
    // above it, closest first.
    let (s, c) = (fidelity(src), fidelity(f));
    let fid = if c <= s { s - c } else { 4 + (c - s) };
    // An opaque picture in an alpha layout: the opaque layouts of its
    // model, tier, fidelity and packing come ahead of the source itself
    // (`Rgb24` before an all-opaque `Rgba`, `Yuv420P` before `Yuva420P`).
    let opaque_first = u8::from(
        !(src.has_alpha()
            && !transparent
            && !f.has_alpha()
            && fid == 0
            && f.is_planar() == src.is_planar()),
    );
    // The source itself leads the rest.
    let own = u8::from(f != src);
    // Alpha: keep it when the source is transparent, do not invent it
    // otherwise.
    let alpha = u8::from(f.has_alpha() != transparent);
    // Packed before planar within RGB (Rgb24 before Gbrp8).
    let planar = u8::from(f.is_planar());
    (
        fam,
        tier,
        opaque_first,
        own,
        alpha,
        fid,
        planar,
        Label::of(f),
    )
}

/// The layouts to offer an encoder for a picture in `src`, in order.
/// `declared` is the encoder's accepted set (empty = undeclared, use
/// the fixed rungs). Every rung but the source itself must be reachable
/// through `oxideav-pixfmt`. The source's transparency is read from its
/// layout; [`ladder_with_alpha`] takes it explicitly (palette alpha,
/// an alpha channel that is fully opaque).
pub(crate) fn ladder(src: PixelFormat, declared: &[PixelFormat]) -> Vec<PixelFormat> {
    ladder_with_alpha(src, src.has_alpha(), declared)
}

/// [`ladder`] for a source whose transparency is known independently of
/// its layout: a `Pal8` picture with a transparent palette entry ranks
/// the alpha-carrying rungs first (`Rgba` before `Rgb24`); an `Rgba`
/// picture whose alpha samples are all full (`transparent = false`)
/// ranks `Rgb24` ahead of `Rgba` itself.
pub(crate) fn ladder_with_alpha(
    src: PixelFormat,
    transparent: bool,
    declared: &[PixelFormat],
) -> Vec<PixelFormat> {
    let mut out = Vec::new();
    for f in ranked(src, transparent, declared) {
        if !out.contains(&f) && reachable(src, f) {
            out.push(f);
        }
    }
    out
}

/// Every candidate of [`ladder_with_alpha`] in rank order, before the
/// pixfmt reachability filter.
fn ranked(src: PixelFormat, transparent: bool, declared: &[PixelFormat]) -> Vec<PixelFormat> {
    let mut rungs: Vec<PixelFormat> = if declared.is_empty() {
        RUNGS.to_vec()
    } else {
        declared.to_vec()
    };
    if declared.is_empty() || declared.contains(&src) {
        rungs.push(src);
    }
    rungs.sort_by_cached_key(|f| rank(src, transparent, *f));
    rungs.dedup();
    rungs
}

#[cfg(test)]
mod tests {
    use super::*;
    use PixelFormat as P;

    fn pos(l: &[P], f: P) -> usize {
        l.iter()
            .position(|x| *x == f)
            .unwrap_or_else(|| panic!("{f:?} not in {l:?}"))
    }

    #[test]
    fn rgb_source_offers_colour_before_grey() {
        let l = ladder(P::Rgb24, &[]);
        assert_eq!(l[0], P::Rgb24);
        assert_eq!(l[1], P::Rgba);
        assert!(pos(&l, P::Yuv444P) < pos(&l, P::Yuv422P));
        assert!(pos(&l, P::Yuv422P) < pos(&l, P::Yuv420P));
        assert!(pos(&l, P::Yuv420P) < pos(&l, P::Gray8));
        assert!(pos(&l, P::Rgb48Le) < pos(&l, P::Yuv444P));
        assert_eq!(*l.last().unwrap(), P::Gray16Le);
        // Alpha sources keep alpha-carrying rungs ahead.
        let l = ladder(P::Rgba, &[]);
        assert_eq!(&l[..2], &[P::Rgba, P::Rgb24]);
        assert!(pos(&l, P::Yuva444P) < pos(&l, P::Yuv444P));
        assert!(pos(&l, P::Yuv420P) < pos(&l, P::Gray8));
    }

    #[test]
    fn yuv_source_walks_down_then_up_then_rgb() {
        let l = ladder(P::Yuv422P, &[]);
        assert_eq!(&l[..3], &[P::Yuv422P, P::Yuv420P, P::Yuv444P]);
        assert!(pos(&l, P::Yuv444P) < pos(&l, P::Rgb24));
        assert!(pos(&l, P::Rgb24) < pos(&l, P::Gray8));
        let l = ladder(P::Yuv420P, &[]);
        assert_eq!(&l[..3], &[P::Yuv420P, P::Yuv422P, P::Yuv444P]);
    }

    #[test]
    fn grey_source_starts_grey_then_rgb() {
        let l = ladder(P::Gray8, &[]);
        assert_eq!(l[0], P::Gray8);
        assert!(pos(&l, P::Gray16Le) < pos(&l, P::Rgb24));
        assert!(pos(&l, P::Rgb24) < pos(&l, P::Yuv444P));
    }

    #[test]
    fn deep_source_prefers_its_tier() {
        let l = ladder(P::Rgb48Le, &[]);
        assert_eq!(&l[..3], &[P::Rgb48Le, P::Rgba64Le, P::Rgb24]);
        let l = ladder(P::Gray16Le, &[]);
        assert_eq!(&l[..2], &[P::Gray16Le, P::Gray8]);
    }

    #[test]
    fn declared_sets_are_ordered_the_same_way_and_skip_an_undeclared_source() {
        let declared = [P::Gray8, P::Yuv420P, P::Yuv444P];
        let l = ladder(P::Rgb24, &declared);
        assert_eq!(l, vec![P::Yuv444P, P::Yuv420P, P::Gray8]);
        let l = ladder(P::Yuv420P, &declared);
        assert_eq!(l, vec![P::Yuv420P, P::Yuv444P, P::Gray8]);
        let l = ladder(P::Gray8, &declared);
        assert_eq!(l, vec![P::Gray8, P::Yuv444P, P::Yuv420P]);
        assert_eq!(ladder(P::Rgba, &[P::Yuv420P]), vec![P::Yuv420P]);
    }

    #[test]
    fn palette_alpha_ranks_alpha_rungs_first() {
        // Pal8 itself has no alpha channel: without palette alpha Rgb24
        // leads, with it Rgba does — in the fixed rungs and in a
        // declared set alike.
        let l = ladder(P::Pal8, &[]);
        assert!(pos(&l, P::Rgb24) < pos(&l, P::Rgba));
        let l = ladder_with_alpha(P::Pal8, true, &[]);
        assert_eq!(&l[..2], &[P::Pal8, P::Rgba]);
        assert!(pos(&l, P::Rgba) < pos(&l, P::Rgb24));
        assert!(pos(&l, P::Rgba64Le) < pos(&l, P::Rgb48Le));
        assert!(pos(&l, P::Yuva444P) < pos(&l, P::Yuv444P));
        let declared = [P::Rgb24, P::Rgba, P::Gray8];
        assert_eq!(
            ladder_with_alpha(P::Pal8, true, &declared),
            vec![P::Rgba, P::Rgb24, P::Gray8]
        );
        assert_eq!(
            ladder_with_alpha(P::Pal8, false, &declared),
            vec![P::Rgb24, P::Rgba, P::Gray8]
        );
    }

    /// The layouts a JPEG encoder declares (8 / 12-bit YCbCr, grey
    /// 8–16, RGB-coded, planar GBR, CMYK) — the set that exposed the
    /// defect: an `Rgba` source ranked `Cmyk` before `Rgb24` because
    /// both are "RGB family, no alpha" and `C` sorts before `R`.
    const JPEG_LIKE: &[P] = &[
        P::YuvJ444P,
        P::YuvJ422P,
        P::YuvJ420P,
        P::Yuv444P,
        P::Yuv422P,
        P::Yuv420P,
        P::Yuv440P,
        P::Yuv444P12Le,
        P::Yuv422P12Le,
        P::Yuv420P12Le,
        P::Gray8,
        P::Gray12Le,
        P::Gray16Le,
        P::Rgb24,
        P::Rgb48Le,
        P::Gbrp8,
        P::Gbrp12Le,
        P::Cmyk,
        P::CmykInverted,
    ];

    #[test]
    fn cmyk_is_a_last_resort_for_three_channel_sources() {
        // Rgba (transparent or not) → Rgb24 first, YCbCr next, CMYK after
        // every additive rung, grey last.
        for transparent in [true, false] {
            let l = ladder_with_alpha(P::Rgba, transparent, JPEG_LIKE);
            assert_eq!(l[0], P::Rgb24, "{l:?}");
            assert_eq!(l[1], P::Gbrp8, "{l:?}");
            assert!(pos(&l, P::YuvJ444P) < pos(&l, P::Cmyk), "{l:?}");
            assert!(pos(&l, P::Yuv420P12Le) < pos(&l, P::Cmyk), "{l:?}");
            assert!(pos(&l, P::Cmyk) < pos(&l, P::Gray8), "{l:?}");
            assert!(pos(&l, P::CmykInverted) < pos(&l, P::Gray8), "{l:?}");
        }
        // The undeclared rungs never contain CMYK at all.
        assert!(!ladder(P::Rgba, &[]).contains(&P::Cmyk));
        // A YCbCr source: its own model, RGB, then CMYK, then grey.
        let l = ladder(P::Yuv420P, JPEG_LIKE);
        assert_eq!(&l[..2], &[P::Yuv420P, P::YuvJ420P]);
        assert!(pos(&l, P::Rgb24) < pos(&l, P::Cmyk));
        assert!(pos(&l, P::Cmyk) < pos(&l, P::Gray8));
        // A grey source: grey, RGB, YCbCr, CMYK.
        let l = ladder(P::Gray8, JPEG_LIKE);
        assert_eq!(&l[..3], &[P::Gray8, P::Gray12Le, P::Gray16Le]);
        assert!(pos(&l, P::Rgb24) < pos(&l, P::YuvJ444P));
        assert!(pos(&l, P::YuvJ444P) < pos(&l, P::Cmyk));
        assert_eq!(*l.last().unwrap(), P::CmykInverted);
        // CMYK is first only for a CMYK source, then RGB, YCbCr, grey.
        let l = ladder(P::Cmyk, JPEG_LIKE);
        assert_eq!(&l[..2], &[P::Cmyk, P::CmykInverted]);
        assert!(pos(&l, P::Rgb24) < pos(&l, P::YuvJ444P));
        assert!(pos(&l, P::YuvJ444P) < pos(&l, P::Gray8));
        // Nothing closer accepted: CMYK is taken rather than grey.
        assert_eq!(
            ladder(P::Rgb24, &[P::Gray8, P::Cmyk]),
            vec![P::Cmyk, P::Gray8]
        );
        // A palette rung is a quantisation: after every true-colour
        // layout, CMYK included, before grey — unless the source is
        // indexed itself.
        assert_eq!(
            ladder(P::Rgb24, &[P::Pal8, P::Gray8, P::Cmyk, P::Yuv420P, P::Rgba]),
            vec![P::Rgba, P::Yuv420P, P::Cmyk, P::Pal8, P::Gray8]
        );
        assert_eq!(ladder(P::Pal8, &[P::Pal8, P::Rgb24])[0], P::Pal8);
    }

    #[test]
    fn opaque_alpha_source_prefers_the_opaque_layout_of_its_model() {
        // Every alpha sample full: Rgb24 leads, the source's own layout
        // follows (still ahead of every other alpha layout).
        let l = ladder_with_alpha(P::Rgba, false, &[]);
        assert_eq!(&l[..3], &[P::Rgb24, P::Rgba, P::Rgb48Le]);
        assert!(pos(&l, P::Yuv444P) < pos(&l, P::Yuva444P));
        let l = ladder_with_alpha(P::Rgba64Le, false, &[]);
        assert_eq!(&l[..2], &[P::Rgb48Le, P::Rgba64Le]);
        let l = ladder_with_alpha(P::Yuva420P, false, &[]);
        assert_eq!(&l[..2], &[P::Yuv420P, P::Yuva420P]);
        // Transparent: the source leads as before.
        let l = ladder_with_alpha(P::Rgba, true, &[]);
        assert_eq!(&l[..2], &[P::Rgba, P::Rgb24]);
        // Declared sets: the same, and the source only when declared.
        let declared = [P::Gray8, P::Rgba, P::Rgb24, P::Bgra];
        assert_eq!(
            ladder_with_alpha(P::Rgba, false, &declared),
            vec![P::Rgb24, P::Rgba, P::Bgra, P::Gray8]
        );
        assert_eq!(
            ladder_with_alpha(P::Rgba, true, &declared),
            vec![P::Rgba, P::Bgra, P::Rgb24, P::Gray8]
        );
        assert_eq!(
            ladder_with_alpha(P::Rgba, false, &[P::Bgra, P::Rgb24]),
            vec![P::Rgb24, P::Bgra]
        );
    }

    /// A PNG-like declared set (grey / RGB, 8 and 16-bit, alpha, indexed).
    const PNG_LIKE: &[P] = &[
        P::Gray8,
        P::Gray16Le,
        P::Ya8,
        P::Ya16Le,
        P::Rgb24,
        P::Rgb48Le,
        P::Rgba,
        P::Rgba64Le,
        P::Pal8,
    ];

    /// A WebP-like declared set (lossless RGB(A), lossy 4:2:0).
    const WEBP_LIKE: &[P] = &[P::Rgba, P::Rgb24, P::Yuv420P];

    #[test]
    fn png_like_and_webp_like_declared_sets() {
        // Opaque RGBA → Rgb24 then itself; transparent → itself first;
        // a transparent palette source keeps Pal8 (declared) first, then
        // the alpha rungs; grey and deep sources stay in their tier.
        assert_eq!(
            &ladder_with_alpha(P::Rgba, false, PNG_LIKE)[..3],
            &[P::Rgb24, P::Rgba, P::Rgb48Le]
        );
        assert_eq!(
            &ladder_with_alpha(P::Rgba, true, PNG_LIKE)[..3],
            &[P::Rgba, P::Rgb24, P::Rgba64Le]
        );
        assert_eq!(
            &ladder_with_alpha(P::Pal8, true, PNG_LIKE)[..3],
            &[P::Pal8, P::Rgba, P::Rgb24]
        );
        assert_eq!(
            &ladder_with_alpha(P::Pal8, false, PNG_LIKE)[..3],
            &[P::Pal8, P::Rgb24, P::Rgba]
        );
        // Grey: its own tier (an opaque alpha channel is harmless) before
        // the deeper one, every grey rung before RGB, the palette last.
        let l = ladder(P::Gray8, PNG_LIKE);
        assert_eq!(&l[..3], &[P::Gray8, P::Ya8, P::Gray16Le]);
        assert!(pos(&l, P::Rgb24) > pos(&l, P::Ya16Le));
        assert!(pos(&l, P::Pal8) > pos(&l, P::Rgba64Le));
        assert_eq!(
            &ladder(P::Rgb48Le, PNG_LIKE)[..3],
            &[P::Rgb48Le, P::Rgba64Le, P::Rgb24]
        );
        assert_eq!(
            &ladder_with_alpha(P::Rgba64Le, false, PNG_LIKE)[..2],
            &[P::Rgb48Le, P::Rgba64Le]
        );
        // A YCbCr source into PNG: RGB (the other additive model), its
        // tier first, never grey while colour is accepted.
        let l = ladder(P::Yuv420P, PNG_LIKE);
        assert_eq!(l[0], P::Rgb24);
        assert!(pos(&l, P::Rgba64Le) < pos(&l, P::Gray8));
        assert!(pos(&l, P::Pal8) < pos(&l, P::Gray8));
        // WebP: 4:2:0 stays 4:2:0, RGBA stays RGBA, grey goes RGB before
        // YCbCr, opaque RGBA goes Rgb24.
        assert_eq!(ladder(P::Yuv420P, WEBP_LIKE)[0], P::Yuv420P);
        assert_eq!(&ladder(P::Rgba, WEBP_LIKE)[..2], &[P::Rgba, P::Rgb24]);
        assert_eq!(
            ladder(P::Gray8, WEBP_LIKE),
            vec![P::Rgb24, P::Rgba, P::Yuv420P]
        );
        assert_eq!(
            &ladder_with_alpha(P::Rgba, false, WEBP_LIKE)[..2],
            &[P::Rgb24, P::Rgba]
        );
        assert_eq!(ladder(P::Yuv444P, WEBP_LIKE)[0], P::Yuv420P);
    }

    /// The twelve packed RGB labels of core 0.1.41.
    const WORDS: &[P] = &[
        P::Rgb555Le,
        P::Rgb555Be,
        P::Bgr555Le,
        P::Bgr555Be,
        P::Rgb565Le,
        P::Rgb565Be,
        P::Bgr565Le,
        P::Bgr565Be,
        P::Rgbx,
        P::Bgrx,
        P::Xrgb,
        P::Xbgr,
    ];

    #[test]
    fn packed_words_and_padded_orders_rank_by_precision() {
        // Every label is RGB, eight bits or less, no alpha.
        for &f in WORDS {
            assert_eq!(family(f), Family::Rgb, "{f:?}");
            assert!(!is_deep(f), "{f:?}");
            assert!(!f.has_alpha(), "{f:?}");
        }
        assert_eq!(precision(P::Bgr555Be), 0);
        assert_eq!(precision(P::Rgb565Le), 1);
        assert_eq!(precision(P::Xbgr), 2);
        assert_eq!(precision(P::Rgb24), 2);
        assert_eq!(precision(P::Rgb48Le), 3);
        // A declared native layout leads (no conversion).
        for &f in WORDS {
            let r = ranked(f, false, &[P::Rgb24, P::Rgba, f, P::Yuv420P]);
            assert_eq!(r[0], f, "{f:?}: {r:?}");
        }
        // A 24-bit source: its own tier (tight or padded), then the
        // deeper one, then the 16-bit word, then the 15-bit one.
        assert_eq!(
            ranked(
                P::Rgb24,
                false,
                &[P::Rgb555Le, P::Rgb565Le, P::Rgb48Le, P::Xrgb]
            ),
            vec![P::Xrgb, P::Rgb48Le, P::Rgb565Le, P::Rgb555Le]
        );
        // A 16-bit word: its tier (byte order or channel order is free),
        // then widening closest first, then the narrower 15-bit word.
        assert_eq!(
            ranked(
                P::Rgb565Le,
                false,
                &[P::Rgb555Le, P::Rgb48Le, P::Rgb24, P::Bgr565Be]
            ),
            vec![P::Bgr565Be, P::Rgb24, P::Rgb48Le, P::Rgb555Le]
        );
        // A 15-bit word widens to the 16-bit word first.
        assert_eq!(
            ranked(P::Bgr555Le, false, &[P::Rgb24, P::Rgb565Le])[0],
            P::Rgb565Le
        );
        // Padding is not alpha: an opaque padded source keeps opaque
        // rungs ahead; a transparent Rgba source is never handed a
        // padded order ahead of an alpha one.
        assert_eq!(
            ranked(P::Bgrx, false, &[P::Rgba, P::Bgra, P::Rgb24])[0],
            P::Rgb24
        );
        assert_eq!(ranked(P::Rgba, true, &[P::Rgbx, P::Bgra])[0], P::Bgra);
        // Opaque Rgba: the padded order of the same tier is an opaque
        // layout like Rgb24, ahead of the source itself.
        let r = ranked(P::Rgba, false, &[P::Rgba, P::Rgbx]);
        assert_eq!(r, vec![P::Rgbx, P::Rgba]);
    }

    #[test]
    fn ladder_filters_by_pixfmt_reachability() {
        // Whatever the pixfmt release converts, the ladder holds the
        // source itself and only rungs pixfmt reaches from it.
        for &f in WORDS {
            let l = ladder(f, &[P::Rgb24, f]);
            assert_eq!(l[0], f);
            assert_eq!(l.contains(&P::Rgb24), reachable(f, P::Rgb24), "{f:?}");
            assert_eq!(pixfmt_describes(f), reachable(f, P::Rgba), "{f:?}");
        }
    }

    #[test]
    fn families_and_tiers() {
        assert_eq!(family(P::YuvJ420P), Family::Yuv);
        assert_eq!(family(P::Nv12), Family::Yuv);
        assert_eq!(family(P::Gbrp8), Family::Rgb);
        assert_eq!(family(P::Pal8), Family::Rgb);
        assert_eq!(family(P::Ya16Le), Family::Gray);
        assert_eq!(family(P::MonoBlack), Family::Gray);
        assert_eq!(family(P::Cmyk), Family::Cmyk);
        assert_eq!(family(P::CmykInverted), Family::Cmyk);
        assert!(is_deep(P::Yuv420P10Le));
        assert!(is_deep(P::RgbaF32Le));
        assert!(!is_deep(P::Bgra));
        assert_eq!(model_distance(Family::Rgb, Family::Rgb), 0);
        assert!(
            model_distance(Family::Rgb, Family::Yuv) < model_distance(Family::Rgb, Family::Cmyk)
        );
        assert!(
            model_distance(Family::Rgb, Family::Cmyk) < model_distance(Family::Rgb, Family::Gray)
        );
        assert!(
            model_distance(Family::Gray, Family::Rgb) < model_distance(Family::Gray, Family::Yuv)
        );
        assert!(
            model_distance(Family::Gray, Family::Yuv) < model_distance(Family::Gray, Family::Cmyk)
        );
        assert!(
            model_distance(Family::Cmyk, Family::Rgb) < model_distance(Family::Cmyk, Family::Yuv)
        );
    }

    #[test]
    fn a_label_is_the_layout_name_and_orders_as_it_does() {
        let all: Vec<P> = crate::fixture::FORMATS
            .iter()
            .chain(crate::fixture::PACKED_WORDS)
            .chain(crate::fixture::JPEG_LIKE_FORMATS)
            .chain(RUNGS)
            .chain(LATE_LABELS)
            .copied()
            .collect();
        assert!(all.len() > 40);
        for &a in &all {
            let name = format!("{a:?}");
            assert!(name.len() < Label::CAP, "{name}");
            assert_eq!(Label::of(a).as_bytes(), name.as_bytes());
            assert!(Label::of(a).starts_with(&name[..2]) && Label::of(a).ends_with(&name[1..]));
            assert!(Label::of(a).contains(&name[1..name.len() - 1]));
            for &b in &all {
                assert_eq!(
                    Label::of(a).cmp(&Label::of(b)),
                    name.cmp(&format!("{b:?}")),
                    "{a:?} {b:?}"
                );
            }
        }
        assert!(!Label::of(P::Rgba).contains("Rgb24") && !Label::of(P::Rgba).ends_with("Le"));
    }
}
