//! Opening: probe → demuxer → decoder through the registries.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;

use std::sync::Arc;

use oxideav_core::{
    BlobKind, CodecParameters, ExecutionContext, Frame, MetadataBlob, OutputParamsWatch,
    PixelFormat, ReadSeek, RuntimeContext, StreamInfo,
};

use crate::image::ticks_to_duration;

use crate::error::{Error, Result};
use crate::image::Image;
use crate::layer::{LayerRecord, Page};
use crate::select::{DecoderRecipe, HardwarePolicy, LAYERS_OPTION, StreamDecoder};

/// What a file decoded to: the container that matched, its metadata and
/// every picture (one for a still; the frames of an animation, burst,
/// sequence or multi-page document in file order).
#[derive(Debug)]
pub struct ImageFile {
    container: String,
    metadata: Vec<(String, String)>,
    /// The container streams' parameters (after the open options'
    /// strip rules), indexed like `Image::stream()` and shared with the
    /// pictures of each stream.
    streams: Vec<Arc<CodecParameters>>,
    images: Vec<Image>,
    /// The `loop_count` pair as plays, resolved when the file was
    /// opened.
    plays: Option<u32>,
}

impl ImageFile {
    /// Registered name of the container that decoded the input
    /// (`"png"`, `"heif"`, `"tiff"`, …).
    pub fn container(&self) -> &str {
        &self.container
    }

    /// Container-level metadata as the demuxer reported it: string
    /// pairs. Opaque payloads (ICC, Exif, XMP, …) are blobs instead —
    /// see [`blobs`](Self::blobs).
    pub fn metadata(&self) -> &[(String, String)] {
        &self.metadata
    }

    /// The animation's loop count as the container states it: the
    /// number of plays, `0` = forever (what `Imagick::getImageIterations`
    /// reports), from the demuxer's `("loop_count", n)` metadata pair;
    /// `None` when the file states none (a GIF without a looping block
    /// plays once).
    ///
    /// The pair counts plays in every format crate: APNG `acTL`
    /// `num_plays`, WebP `ANIM` Loop Count and JPEG XL `num_loops` as
    /// stored, and a GIF's NETSCAPE2.0 field — which counts the repeats
    /// *after* the first pass (`docs/image/gif/netscape2.0-loop-extension.md`)
    /// — as `n + 1`. `oxideav-gif` up to 0.0.17 reported that field as
    /// it is; such a registration is recognised (its decoder declares
    /// no `layers` option, which arrived together with the plays
    /// convention) and the `+ 1` is applied here, so the answer is the
    /// same with either.
    pub fn loop_count(&self) -> Option<u32> {
        self.plays
    }

    /// The animation's canvas, `(width, height)`: the size of the
    /// stream the primary picture came from, which every layer of that
    /// stream is placed on ([`Image::canvas_size`] of the primary
    /// picture).
    pub fn canvas_size(&self) -> (u32, u32) {
        self.primary().canvas_size()
    }

    /// The background colour the container states, straight 16-bit
    /// RGBA: the demuxer's
    /// [`BACKGROUND_COLOR_KEY`](crate::BACKGROUND_COLOR_KEY) metadata
    /// pair (GIF Background Color Index, WebP `ANIM` Background Color,
    /// PNG `bKGD`). `None` when the file states none or the value does
    /// not parse. Whether an animation is composited on it is
    /// [`canvas_background`](Self::canvas_background).
    pub fn background(&self) -> Option<[u16; 4]> {
        self.metadata
            .iter()
            .find(|(k, _)| k == crate::layer::BACKGROUND_COLOR_KEY)
            .and_then(|(_, v)| crate::layer::parse_background(v))
    }

    /// The colour an animation's canvas starts as and a
    /// [`Dispose::Background`](crate::Dispose::Background) frame leaves
    /// behind: [`background`](Self::background), except for PNG, where
    /// `bKGD` is a suggestion to a viewer that cannot show transparency
    /// and an APNG canvas is cleared to transparent black whatever the
    /// chunk says (`None` for containers `png` / `apng`).
    ///
    /// For a GIF this is the Background Color Index entry — what
    /// `oxideav-gif`'s own compositor and `ffmpeg` restore to after a
    /// "restore to background" disposal; ImageMagick shows the area
    /// transparent instead. To composite the ImageMagick way, give the
    /// sequence a transparent background
    /// (`file.layers()?.with_background_rgba8([0; 4])`).
    pub fn canvas_background(&self) -> Option<[u16; 4]> {
        if matches!(self.container.as_str(), "png" | "apng") {
            return None;
        }
        self.background()
    }

    /// The file as a layer sequence: its frames with the canvas, loop
    /// count and background stated once
    /// ([`LayerSequence::from_file`](crate::LayerSequence::from_file)).
    /// The frames are cloned (their pixels are copied); the file's
    /// own pictures are untouched. The frames are the file's own
    /// rectangles when it was opened with [`OpenOptions::layers`] and
    /// its decoder offers them; else they are the composited canvases
    /// (the sequence plays the same either way).
    pub fn layers(&self) -> Result<crate::LayerSequence> {
        crate::LayerSequence::from_file(self)
    }

    /// The file's metadata blobs: the stream-level blobs of the stream
    /// the primary picture came from (what the demuxer put on that
    /// stream's `CodecParameters` — the ICC profile, Exif, XMP of the
    /// file as a whole). Per-picture blobs are on each [`Image`].
    pub fn blobs(&self) -> &[MetadataBlob] {
        self.stream_blobs(self.images[0].stream())
    }

    /// The stream-level blobs of container stream `index` (empty for a
    /// stream the gateway did not decode or an index out of range).
    pub fn stream_blobs(&self, index: usize) -> &[MetadataBlob] {
        self.streams
            .get(index)
            .map(|p| p.blobs())
            .unwrap_or_default()
    }

    /// The first file-level blob of `kind` (see [`blobs`](Self::blobs)).
    pub fn blob(&self, kind: &BlobKind) -> Option<&MetadataBlob> {
        self.blobs().iter().find(|b| b.is(kind))
    }

    /// The file's ICC profile (`BlobKind::ICC`), stream level. The
    /// primary picture's [`Image::icc`] also consults its own frame
    /// record first.
    pub fn icc(&self) -> Option<&[u8]> {
        self.blob(&BlobKind::ICC).map(|b| b.data.as_slice())
    }

    /// The file's Exif block (`BlobKind::EXIF`), stream level.
    pub fn exif(&self) -> Option<&[u8]> {
        self.blob(&BlobKind::EXIF).map(|b| b.data.as_slice())
    }

    /// The file's XMP packet (`BlobKind::XMP`), stream level.
    pub fn xmp(&self) -> Option<&[u8]> {
        self.blob(&BlobKind::XMP).map(|b| b.data.as_slice())
    }

    /// The file's IPTC datasets (`BlobKind::IPTC`), stream level.
    pub fn iptc(&self) -> Option<&[u8]> {
        self.blob(&BlobKind::IPTC).map(|b| b.data.as_slice())
    }

    /// True when any stream or any picture carries a blob.
    pub fn has_metadata(&self) -> bool {
        self.streams.iter().any(|p| !p.blobs().is_empty())
            || self.images.iter().any(|i| !i.frame_blobs().is_empty())
    }

    /// Keep only the blobs `keep` accepts, on every stream and every
    /// picture (both levels) — the post-open counterpart of
    /// [`OpenOptions::strip_blobs`].
    pub fn retain_blobs(&mut self, mut keep: impl FnMut(&MetadataBlob) -> bool) {
        // Pictures of one stream share its parameters: filter each
        // distinct set once and re-point the pictures that held it, so
        // the sharing survives (a picture given its own parameters by
        // the caller is filtered on its own).
        type Shared = Arc<CodecParameters>;
        fn filter(
            seen: &mut Vec<(Shared, Shared)>,
            keep: &mut dyn FnMut(&MetadataBlob) -> bool,
            p: &Shared,
        ) -> Shared {
            if let Some((_, f)) = seen.iter().find(|(o, _)| Arc::ptr_eq(o, p)) {
                return f.clone();
            }
            let f = if p.blobs().iter().all(&mut *keep) {
                p.clone()
            } else {
                let mut c = (**p).clone();
                c.blobs.retain(|b| keep(b));
                Arc::new(c)
            };
            seen.push((p.clone(), f.clone()));
            f
        }
        let mut seen: Vec<(Shared, Shared)> = Vec::new();
        for p in &mut self.streams {
            *p = filter(&mut seen, &mut keep, p);
        }
        for img in &mut self.images {
            let shared = filter(&mut seen, &mut keep, img.params_arc());
            img.set_params_arc(shared);
            img.retain_frame_blobs(&mut keep);
        }
    }

    /// Drop every blob on every stream and every picture; the string
    /// metadata stays. The post-open counterpart of
    /// [`OpenOptions::strip_metadata`].
    pub fn strip_metadata(&mut self) {
        self.retain_blobs(|_| false);
    }

    /// The primary picture: the first decoded frame.
    pub fn primary(&self) -> &Image {
        &self.images[0]
    }

    /// Every decoded picture in file order.
    pub fn frames(&self) -> &[Image] {
        &self.images
    }

    /// Consume the file, keeping the pictures.
    pub fn into_frames(self) -> Vec<Image> {
        self.images
    }

    /// Consume the file, keeping the primary picture.
    pub fn into_primary(mut self) -> Image {
        self.images.swap_remove(0)
    }

    /// Every decoded picture, mutably (set delays before re-encoding,
    /// replace a frame, …).
    pub fn frames_mut(&mut self) -> &mut [Image] {
        &mut self.images
    }

    /// Iterate the pictures in file order.
    pub fn iter(&self) -> std::slice::Iter<'_, Image> {
        self.images.iter()
    }

    /// Number of decoded pictures (always at least one).
    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// Never true: an `ImageFile` always holds at least one picture.
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }
}

impl IntoIterator for ImageFile {
    type Item = Image;
    type IntoIter = std::vec::IntoIter<Image>;
    fn into_iter(self) -> Self::IntoIter {
        self.images.into_iter()
    }
}

impl<'a> IntoIterator for &'a ImageFile {
    type Item = &'a Image;
    type IntoIter = std::slice::Iter<'a, Image>;
    fn into_iter(self) -> Self::IntoIter {
        self.images.iter()
    }
}

/// Knobs for [`open_with`] / [`decode_bytes_with`] / [`decode_reader`].
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct OpenOptions {
    /// Stop after this many pictures (`Some(1)` decodes only the
    /// primary image of an animation); `None` decodes everything.
    /// `Some(0)` is treated as `Some(1)`: a file always yields its
    /// primary picture.
    pub max_frames: Option<usize>,
    /// File-extension hint for the container probe (without the dot).
    /// [`open`] fills it from the path.
    pub ext_hint: Option<String>,
    /// Options handed to the decoder through `CodecParameters::options`
    /// (names from the codec's declared decoder schema; unknown names
    /// fail inside the decoder).
    pub decoder_options: Vec<(String, String)>,
    /// Budget of decoded pixels over the whole file (every kept picture's
    /// `width × height` summed). Checked from the stream geometry before
    /// a decoder is created and again before each picture is kept, so an
    /// oversized file fails with [`crate::ImageError::LimitExceeded`]
    /// before its pixels are decoded. `None` = unlimited.
    pub max_pixels: Option<u64>,
    /// Container names the probe may resolve to; `None` = any. Checked
    /// right after the probe, before the demuxer parses the header, and
    /// refused with [`crate::ImageError::Restricted`]. Names compare
    /// case-insensitively.
    pub allow_containers: Option<Vec<String>>,
    /// Container names refused after the probe (wins over the allow
    /// list).
    pub deny_containers: Vec<String>,
    /// Codec ids the file's video streams may carry; `None` = any.
    /// Checked from the demuxer's stream table before any decoder is
    /// created — one header parse — and refused with
    /// [`crate::ImageError::Restricted`]. Streams the gateway never
    /// decodes (audio, data) are not checked.
    pub allow_codecs: Option<Vec<String>>,
    /// Codec ids refused on any video stream (wins over the allow list).
    pub deny_codecs: Vec<String>,
    /// Drop every metadata blob — stream level and per picture — as the
    /// file is opened, so nothing embedded (ICC, Exif, XMP, …) reaches
    /// the pictures or a later `encode`. The container's string
    /// metadata is unaffected. Default `false`: everything is kept.
    pub strip_metadata: bool,
    /// Blob kinds dropped at both levels when `strip_metadata` is off
    /// (`BlobKind::EXIF` to shed location data, say).
    pub strip_blobs: Vec<BlobKind>,
    /// Execution budget handed to every decoder the gateway creates
    /// (`Decoder::set_execution_context`, before the first packet),
    /// so budgeted codecs parallelise through the gateway. `None` (the
    /// default) is a caller-set `threads` decoder option when there is
    /// one, else the host's parallelism (`ExecutionContext::auto()`);
    /// `ExecutionContext::serial()` pins a decode to one worker. Where
    /// the decoder's declared option schema has a `threads` option the
    /// caller did not set, the budget is forwarded through it as well.
    pub execution: Option<ExecutionContext>,
    /// Layout every picture is converted to after decoding (through
    /// `oxideav-pixfmt`). `None` — the default — keeps the layout each
    /// decoder emitted, whatever it is (YCbCr, a packed 16-bit RGB
    /// word, a padded 32-bit order, CMYK, …): the gateway never
    /// converts on its own. A layout pixfmt cannot reach from a
    /// picture's fails the open.
    pub pixel_format: Option<PixelFormat>,
    /// The part hardware-accelerated decoders play when a codec has
    /// several registered implementations. The default,
    /// [`HardwarePolicy::SoftwareFirst`], decodes with a software
    /// implementation and turns to a hardware one only when no software
    /// implementation takes the stream. [`HardwarePolicy`] has the
    /// order candidates are tried in, the fallback rule and the error
    /// reported when all of them fail.
    pub hardware: HardwarePolicy,
    /// Open an animation as its stored layers instead of composited
    /// canvases: every decoder whose option schema declares a `layers`
    /// option is created with it on, and hands out each frame as the
    /// file's own rectangle — with its offset on the canvas, disposal
    /// and blending ([`Image::page`], [`Image::dispose`],
    /// [`Image::blend`]) — rather than the canvas as displayed. A
    /// decoder that declares no such option decodes as it always does
    /// (full canvases, which are a valid layer list too), so the flag
    /// never fails an open; [`opens_layers`] answers beforehand.
    ///
    /// Default `false`: pictures come out as displayed, ready to show.
    /// A `layers` entry in `decoder_options` wins over this flag.
    pub layers: bool,
}

impl OpenOptions {
    /// Open animations as their stored layers (see the `layers`
    /// field).
    pub fn with_layers(mut self, layers: bool) -> Self {
        self.layers = layers;
        self
    }

    /// Choose the part hardware decoders play (see the `hardware`
    /// field).
    pub fn with_hardware(mut self, policy: HardwarePolicy) -> Self {
        self.hardware = policy;
        self
    }

    /// Convert every picture to `f` after decoding (see the field).
    pub fn with_pixel_format(mut self, f: PixelFormat) -> Self {
        self.pixel_format = Some(f);
        self
    }

    /// Defaults: every frame, no extension hint.
    pub fn new() -> Self {
        Self::default()
    }

    /// Hand this execution budget to every decoder (see the field).
    pub fn with_execution_context(mut self, ctx: ExecutionContext) -> Self {
        self.execution = Some(ctx);
        self
    }

    /// Budget every decoder to at most `n` workers (`0` and `1` mean
    /// serial).
    pub fn with_threads(self, n: usize) -> Self {
        self.with_execution_context(ExecutionContext::with_threads(n))
    }

    /// Run every decoder single-threaded.
    pub fn serial(self) -> Self {
        self.with_execution_context(ExecutionContext::serial())
    }

    /// The budget decoders receive: the configured one; else a
    /// caller-set `threads` decoder option, so a codec that reads both
    /// channels hears one number; else the host's.
    pub fn execution_context(&self) -> ExecutionContext {
        self.execution
            .clone()
            .or_else(|| threads_option(&self.decoder_options))
            .unwrap_or_else(ExecutionContext::auto)
    }

    /// Decode at most `n` pictures.
    pub fn with_max_frames(mut self, n: usize) -> Self {
        self.max_frames = Some(n);
        self
    }

    /// Hint the container probe with a file extension.
    pub fn with_ext_hint(mut self, ext: impl Into<String>) -> Self {
        self.ext_hint = Some(ext.into());
        self
    }

    /// Add one decoder option.
    pub fn with_decoder_option(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.decoder_options.push((name.into(), value.into()));
        self
    }

    /// Replace the decoder options.
    pub fn with_decoder_options(mut self, options: Vec<(String, String)>) -> Self {
        self.decoder_options = options;
        self
    }

    /// Cap the decoded pixels (see the field).
    pub fn with_max_pixels(mut self, n: u64) -> Self {
        self.max_pixels = Some(n);
        self
    }

    /// Only these containers may open (see the field).
    pub fn with_allow_containers<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allow_containers = Some(names.into_iter().map(Into::into).collect());
        self
    }

    /// Refuse these containers (see the field).
    pub fn with_deny_containers<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.deny_containers = names.into_iter().map(Into::into).collect();
        self
    }

    /// Only these codecs may be decoded (see the field).
    pub fn with_allow_codecs<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allow_codecs = Some(ids.into_iter().map(Into::into).collect());
        self
    }

    /// Refuse these codecs (see the field).
    pub fn with_deny_codecs<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.deny_codecs = ids.into_iter().map(Into::into).collect();
        self
    }

    /// Keep (`true`, the default) or drop every metadata blob while
    /// opening (see the `strip_metadata` field).
    pub fn with_metadata(mut self, keep: bool) -> Self {
        self.strip_metadata = !keep;
        self
    }

    /// Drop every metadata blob while opening.
    pub fn without_metadata(self) -> Self {
        self.with_metadata(false)
    }

    /// Drop these blob kinds while opening (see the field).
    pub fn with_stripped_blobs<I, K>(mut self, kinds: I) -> Self
    where
        I: IntoIterator<Item = K>,
        K: Into<BlobKind>,
    {
        self.strip_blobs = kinds.into_iter().map(Into::into).collect();
        self
    }

    /// Whether a blob survives these options.
    fn keeps(&self, blob: &MetadataBlob) -> bool {
        !self.strip_metadata && !self.strip_blobs.iter().any(|k| blob.is(k))
    }

    /// Apply the strip rules to a stream's parameters.
    fn filter_params(&self, params: &mut CodecParameters) {
        if self.strip_metadata || !self.strip_blobs.is_empty() {
            params.blobs.retain(|b| self.keeps(b));
        }
    }
}

/// A caller-set `threads` option as a budget, when it parses.
pub(crate) fn threads_option(options: &[(String, String)]) -> Option<ExecutionContext> {
    options
        .iter()
        .find(|(k, _)| k == "threads")
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .map(ExecutionContext::with_threads)
}

/// The allow / deny rule: a denied name loses; otherwise an allow list,
/// when present, must contain it. Case-insensitive.
fn permitted(name: &str, allow: Option<&[String]>, deny: &[String]) -> bool {
    if deny.iter().any(|d| d.eq_ignore_ascii_case(name)) {
        return false;
    }
    match allow {
        Some(list) => list.iter().any(|a| a.eq_ignore_ascii_case(name)),
        None => true,
    }
}

/// Open and decode an image file through the registries in `ctx`.
pub fn open(ctx: &RuntimeContext, path: impl AsRef<Path>) -> Result<ImageFile> {
    open_with(ctx, path, &OpenOptions::default())
}

/// [`open`] with options. The path's extension becomes the probe hint
/// unless the options carry one.
pub fn open_with(
    ctx: &RuntimeContext,
    path: impl AsRef<Path>,
    opts: &OpenOptions,
) -> Result<ImageFile> {
    let path = path.as_ref();
    let mut opts = opts.clone();
    if opts.ext_hint.is_none() {
        opts.ext_hint = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
    }
    let file = File::open(path)?;
    decode_reader(ctx, Box::new(BufReader::new(file)), &opts)
}

/// Decode an in-memory file. The demuxer needs an owned seekable
/// reader, so the slice is copied once; [`decode_vec`] avoids that.
pub fn decode_bytes(ctx: &RuntimeContext, bytes: &[u8]) -> Result<ImageFile> {
    decode_bytes_with(ctx, bytes, &OpenOptions::default())
}

/// [`decode_bytes`] with options.
pub fn decode_bytes_with(
    ctx: &RuntimeContext,
    bytes: &[u8],
    opts: &OpenOptions,
) -> Result<ImageFile> {
    decode_vec_with(ctx, bytes.to_vec(), opts)
}

/// Decode an in-memory file without copying it.
pub fn decode_vec(ctx: &RuntimeContext, bytes: Vec<u8>) -> Result<ImageFile> {
    decode_vec_with(ctx, bytes, &OpenOptions::default())
}

/// [`decode_vec`] with options.
pub fn decode_vec_with(
    ctx: &RuntimeContext,
    bytes: Vec<u8>,
    opts: &OpenOptions,
) -> Result<ImageFile> {
    decode_reader(ctx, Box::new(Cursor::new(bytes)), opts)
}

/// Decode from any seekable reader: probe the container, open its
/// demuxer, decode every video stream with a registered decoder and
/// collect the pictures.
///
/// A codec with several registered implementations is decoded by the
/// first that takes the stream, in the order and with the fallback
/// [`HardwarePolicy`] describes ([`OpenOptions::hardware`]). A video
/// stream whose codec has no registered decoder is skipped. One whose
/// every candidate refuses is an error — the candidates' own, as
/// [`HardwarePolicy`] picks it — when the stream would have given the
/// file's first picture or the file yields no picture at all; behind
/// an already decoded picture it is skipped like an unknown codec.
pub fn decode_reader(
    ctx: &RuntimeContext,
    mut reader: Box<dyn ReadSeek>,
    opts: &OpenOptions,
) -> Result<ImageFile> {
    let container = ctx
        .containers
        .probe_input(reader.as_mut(), opts.ext_hint.as_deref())
        .map_err(|e| match e {
            oxideav_core::Error::FormatNotFound(msg) => {
                Error::UnknownFormat(codec_only_hint(ctx, opts.ext_hint.as_deref(), msg))
            }
            other => Error::Core(other),
        })?;
    if !permitted(
        &container,
        opts.allow_containers.as_deref(),
        &opts.deny_containers,
    ) {
        return Err(Error::restricted(format!(
            "container '{container}' is not permitted by the open options"
        )));
    }
    let mut demuxer = ctx
        .containers
        .open_demuxer(&container, reader, &ctx.codecs)
        .map_err(|e| match e {
            // An extension registered by a codec-only crate probes to a
            // container name that has no demuxer.
            oxideav_core::Error::FormatNotFound(msg) => {
                Error::UnknownFormat(codec_only_hint(ctx, Some(&container), msg))
            }
            other => Error::Core(other),
        })?;
    let mut streams: Vec<StreamInfo> = demuxer.streams().to_vec();
    // The strip rules apply before anything downstream sees the
    // parameters: the decoder, the pictures, a later encode.
    for s in &mut streams {
        opts.filter_params(&mut s.params);
    }
    let metadata = demuxer.metadata().to_vec();
    // The codec lists are checked from the stream table alone: no
    // decoder exists yet, so a refused file costs one header parse.
    for s in &streams {
        if s.params.media_type != oxideav_core::MediaType::Video {
            continue;
        }
        let id = s.params.codec_id.as_str();
        if !permitted(id, opts.allow_codecs.as_deref(), &opts.deny_codecs) {
            return Err(Error::restricted(format!(
                "codec '{id}' (stream {} of container '{container}') is not permitted by the \
                 open options",
                s.index
            )));
        }
    }

    // The pictures of a stream share its parameters (one copy of the
    // stream's blobs, however many pages or frames). What a decoder
    // reports about its output (`Decoder::output_params`: layout,
    // emitted size, colour signal) is merged over its stream's copy —
    // before the first picture, and again whenever the decoder signals
    // a change; frames carry no format fields of their own.
    let mut shared: Vec<Arc<CodecParameters>> =
        streams.iter().map(|s| Arc::new(s.params.clone())).collect();
    let mut decoded: Vec<DecodedParams> = streams
        .iter()
        .map(|s| DecodedParams {
            params: s.params.clone(),
            watch: OutputParamsWatch::new(),
            layer: None,
        })
        .collect();
    // One decoder per video stream; other streams are skipped.
    let budget = opts.max_pixels.unwrap_or(u64::MAX);
    let execution = opts.execution_context();
    let mut decoders: Vec<Option<StreamDecoder>> = Vec::with_capacity(streams.len());
    // Streams whose every decoder candidate refused at construction.
    let mut refused: Vec<Option<oxideav_core::Error>> = Vec::with_capacity(streams.len());
    for s in &streams {
        let mut dec = None;
        let mut refusal = None;
        if s.params.media_type == oxideav_core::MediaType::Video {
            let px = pixels_of(&s.params);
            if px > budget {
                return Err(Error::limit(format!(
                    "stream {} is {}x{} = {px} pixels, over the {budget}-pixel budget",
                    s.index,
                    s.params.width.unwrap_or(0),
                    s.params.height.unwrap_or(0)
                )));
            }
            let mut params = s.params.clone();
            for (k, v) in &opts.decoder_options {
                params.options = params.options.set(k.clone(), v.clone());
            }
            let recipe = DecoderRecipe {
                params,
                // The budget travels as the `threads` option too, where
                // the decoder declares one and the caller set none.
                threads: (!opts.decoder_options.iter().any(|(k, _)| k == "threads"))
                    .then(|| execution.threads.to_string()),
                layers: opts.layers
                    && !opts.decoder_options.iter().any(|(k, _)| k == LAYERS_OPTION),
                execution: execution.clone(),
            };
            match StreamDecoder::open(&ctx.codecs, recipe, opts.hardware) {
                Ok(d) => dec = d,
                Err(e) => refusal = Some(e),
            }
        }
        decoders.push(dec);
        refused.push(refusal);
    }
    for ((dec, d), sh) in decoders.iter().zip(&mut decoded).zip(&mut shared) {
        if let Some(dec) = dec
            && d.watch.prime(dec.decoder(), &mut d.params)
        {
            *sh = Arc::new(d.params.clone());
        }
    }
    if decoders.iter().all(Option::is_none) {
        // A registered decoder that refuses is the file's error; a
        // codec nobody decodes is not a picture.
        return Err(match refused.into_iter().flatten().next() {
            Some(e) => Error::Core(e),
            None => Error::NoImage(format!(
                "container '{container}' has no video stream with a registered decoder"
            )),
        });
    }

    // At least the primary picture: `Some(0)` behaves like `Some(1)`.
    let limit = opts.max_frames.unwrap_or(usize::MAX).max(1);
    let mut images = Vec::new();
    let mut spent: u64 = 0;
    // Packet timing per stream, consumed as frames come out: the
    // decoders of image codecs are one-in/one-out, and a frame that
    // carries its own `pts` is matched to the packet with that `pts`.
    let mut timing: Vec<VecDeque<(Option<i64>, Option<i64>)>> =
        (0..streams.len()).map(|_| VecDeque::new()).collect();
    'pump: loop {
        if images.len() >= limit {
            break;
        }
        match demuxer.next_packet() {
            Ok(pkt) => {
                let idx = pkt.stream_index as usize;
                // The stream that opens the file has no decoder that
                // takes it: its error, not a later stream's picture
                // promoted to primary.
                if images.is_empty()
                    && let Some(e) = refused.get_mut(idx).and_then(Option::take)
                {
                    return Err(e.into());
                }
                if let Some(Some(dec)) = decoders.get_mut(idx) {
                    timing[idx].push_back((pkt.pts, pkt.duration));
                    dec.send_packet(pkt)?;
                    drain(
                        dec,
                        (&streams[idx], &mut shared[idx], &mut decoded[idx]),
                        idx,
                        &mut timing[idx],
                        &mut images,
                        limit,
                        (&mut spent, budget),
                        opts,
                    )?;
                }
            }
            Err(oxideav_core::Error::Eof) => {
                for (i, slot) in decoders.iter_mut().enumerate() {
                    if let Some(dec) = slot {
                        dec.flush()?;
                        drain(
                            dec,
                            (&streams[i], &mut shared[i], &mut decoded[i]),
                            i,
                            &mut timing[i],
                            &mut images,
                            limit,
                            (&mut spent, budget),
                            opts,
                        )?;
                    }
                }
                break 'pump;
            }
            Err(e) => return Err(e.into()),
        }
    }
    if images.is_empty() {
        return Err(match refused.into_iter().flatten().next() {
            Some(e) => Error::Core(e),
            None => Error::NoImage(format!("container '{container}' decoded no picture")),
        });
    }
    resolve_delays(&mut images, streams.len());
    let plays = plays_of(ctx, &container, &metadata, &streams);
    let mut file = ImageFile {
        container,
        metadata,
        streams: shared,
        images,
        plays,
    };
    // Every picture carries the file's string metadata (one shared
    // copy) and its loop count, so an encode of the pictures writes
    // them back without the caller threading the file through.
    let text = Arc::new(file.metadata.clone());
    for img in &mut file.images {
        img.set_container_metadata_shared(text.clone());
        img.set_loop_count(plays);
    }
    // A layout asked for by the caller: every picture converted once,
    // after decoding. Without one the pictures keep the layout their
    // decoder emitted.
    if let Some(dst) = opts.pixel_format {
        for img in &mut file.images {
            if img.format() != dst {
                *img = img.to_format(dst)?;
            }
        }
    }
    Ok(file)
}

/// The demuxer's `loop_count` pair as plays (`0` = forever).
///
/// The pair counts plays in every format crate. `oxideav-gif` up to
/// 0.0.17 reported the NETSCAPE2.0 field as stored — the repeats after
/// the first pass — and an application may register that version: it
/// is told apart by its decoder, which declares no `layers` option
/// (the option and the plays convention arrived in one release), and
/// its count gets the `+ 1` here. The registry is asked only for a
/// `gif` file that states a finite count.
fn plays_of(
    ctx: &RuntimeContext,
    container: &str,
    metadata: &[(String, String)],
    streams: &[StreamInfo],
) -> Option<u32> {
    let raw: u32 = metadata
        .iter()
        .find(|(k, _)| k == "loop_count")
        .and_then(|(_, v)| v.trim().parse().ok())?;
    let repeats = raw > 0
        && container == "gif"
        && !streams.iter().any(|s| {
            crate::select::any_decoder_declares(&ctx.codecs, &s.params.codec_id, LAYERS_OPTION)
        });
    Some(if repeats { raw.saturating_add(1) } else { raw })
}

/// Whether [`OpenOptions::layers`] opens `format` (a container name or
/// file extension) as stored layers: a decoder registered for the
/// container's codec declares the `layers` option. `false` for a
/// format whose decoder always composites, and for a name nothing
/// claims; the codec a particular file carries is known only once it
/// is opened.
pub fn opens_layers(ctx: &RuntimeContext, format: &str) -> bool {
    let support = crate::save::support(ctx, format);
    let Some(container) = support.container() else {
        return false;
    };
    crate::save::container_codecs(ctx, container, support.format())
        .iter()
        .any(|id| crate::select::any_decoder_declares(&ctx.codecs, id, LAYERS_OPTION))
}

/// A stream's parameters with its decoder's report merged in, and the
/// watch that keeps them current.
struct DecodedParams {
    params: CodecParameters,
    watch: OutputParamsWatch,
    /// The stream's parameters at a layer's own size, for the stream
    /// parameters they were made from: consecutive layers of one size
    /// share them.
    layer: Option<(Arc<CodecParameters>, Arc<CodecParameters>)>,
}

impl DecodedParams {
    /// `shared` with the size `width × height`.
    fn layer_params(
        &mut self,
        shared: &Arc<CodecParameters>,
        width: u32,
        height: u32,
    ) -> Arc<CodecParameters> {
        if let Some((from, sized)) = &self.layer
            && Arc::ptr_eq(from, shared)
            && (sized.width, sized.height) == (Some(width), Some(height))
        {
            return sized.clone();
        }
        let mut params = (**shared).clone();
        params.width = Some(width);
        params.height = Some(height);
        let sized = Arc::new(params);
        self.layer = Some((shared.clone(), sized.clone()));
        sized
    }
}

/// Pull every ready frame out of a decoder.
#[allow(clippy::too_many_arguments)]
fn drain(
    dec: &mut StreamDecoder,
    (info, shared, decoded): (&StreamInfo, &mut Arc<CodecParameters>, &mut DecodedParams),
    stream_index: usize,
    timing: &mut VecDeque<(Option<i64>, Option<i64>)>,
    images: &mut Vec<Image>,
    limit: usize,
    (spent, budget): (&mut u64, u64),
    opts: &OpenOptions,
) -> Result<()> {
    let stream = &info.params;
    loop {
        if images.len() >= limit {
            return Ok(());
        }
        let received = dec.receive_frame();
        if dec.take_swapped() {
            // Another implementation took over before the first
            // picture: what the previous one reported about its output
            // is forgotten, and the new one is read from the stream's
            // own parameters.
            decoded.params = stream.clone();
            decoded.watch.reset();
            decoded.layer = None;
            decoded.watch.prime(dec.decoder(), &mut decoded.params);
            *shared = Arc::new(decoded.params.clone());
        }
        match received {
            // A mid-stream shape change announced in band, just before
            // the first picture of the new shape: fold it into the
            // stream's parameters so the pictures after it are labelled
            // with their own shape. It is not a picture — it takes no
            // index, no packet timing and no pixel budget.
            Ok(event @ Frame::StreamParams(_)) => {
                if decoded.watch.observe_frame(&event, &mut decoded.params) {
                    *shared = Arc::new(decoded.params.clone());
                }
            }
            Ok(Frame::Video(vf)) => {
                // The parameters describing this picture: the decoder's
                // report (read on the first picture and whenever its
                // generation moves — one integer compare otherwise; an
                // in-band event above has already been merged, and the
                // generation that moved with it merges to no change)
                // over the stream's. The gateway never labels a picture
                // with a layout the decoder did not emit. Pictures
                // already built keep the parameters they were built
                // with (copy on write).
                if decoded.watch.observe(dec.decoder(), &mut decoded.params) {
                    *shared = Arc::new(decoded.params.clone());
                }
                // A frame that is a layer of its stream's canvas says
                // so in a record: its planes hold the record's size,
                // the stream's size being the canvas.
                let record = match vf.blob(&LayerRecord::kind()) {
                    Some(blob) => Some(LayerRecord::from_bytes(&blob.data).ok_or_else(|| {
                        Error::invalid(format!(
                            "picture {} of stream {stream_index} (codec '{}') carries a \
                             malformed '{}' record",
                            images.len(),
                            stream.codec_id,
                            LayerRecord::KIND
                        ))
                    })?),
                    None => None,
                };
                let canvas = (shared.width, shared.height);
                let own = match record {
                    Some(r) if (Some(r.width), Some(r.height)) != canvas => {
                        decoded.layer_params(shared, r.width, r.height)
                    }
                    _ => shared.clone(),
                };
                let px = pixels_of(&own);
                if spent.saturating_add(px) > budget {
                    return Err(Error::limit(format!(
                        "picture {} would bring the decoded total to {} pixels, over the \
                         {budget}-pixel budget",
                        images.len(),
                        spent.saturating_add(px)
                    )));
                }
                *spent += px;
                // The packet this frame came from: by pts when the
                // decoder preserved it, else the oldest unmatched one.
                let matched = vf
                    .pts
                    .and_then(|p| timing.iter().position(|(q, _)| *q == Some(p)))
                    .and_then(|i| timing.remove(i))
                    .or_else(|| timing.pop_front());
                let (pts, duration) = match matched {
                    Some((p, d)) => (p.or(vf.pts), d),
                    None => (vf.pts, None),
                };
                // Every image demuxer declares its native layout on the
                // stream (IMAGE_CRATE_API fleet-sweep ruling), so neither
                // the stream nor the decoder knowing it is a defect, not
                // something to guess from the plane count (Rgba vs Bgra
                // vs Yuv444P are indistinguishable by geometry).
                if shared.pixel_format.is_none() {
                    return Err(Error::invalid(format!(
                        "stream of codec '{}' declares no pixel format and its decoder \
                         reports none",
                        stream.codec_id
                    )));
                }
                let index = images.len();
                // Without a record a decoded picture is the whole canvas
                // as displayed (the format crates composite their
                // animations unless asked for layers): drawn onto a
                // canvas it replaces what was there.
                // The planes must hold the shape the stream parameters
                // state: a decoder that changed shape without saying so
                // (no event, no generation bump) is reported here rather
                // than handed out under the old label.
                let mut img = Image::from_video_frame_shared(vf, own)
                    .map_err(|e| match e {
                        Error::InvalidData(msg) => Error::invalid(format!(
                            "picture {index} of stream {stream_index} (codec '{}') does not \
                             match the shape its decoder reports: {msg}",
                            stream.codec_id
                        )),
                        other => other,
                    })?
                    .with_index(index)
                    .with_blend(crate::layer::Blend::Source);
                if let Some(r) = record {
                    // The record is the picture's layer fields; it is
                    // written again from them, not carried as a blob.
                    img.retain_frame_blobs(|b| !b.is(&LayerRecord::kind()));
                    let side = |stated: u32, stream: Option<u32>| match stated {
                        0 => stream.unwrap_or(0),
                        n => n,
                    };
                    img.set_page(
                        Page::new(side(r.page.width, canvas.0), side(r.page.height, canvas.1))
                            .with_offset(r.page.x, r.page.y),
                    );
                    img.set_dispose(r.dispose);
                    img.set_blend(r.blend);
                }
                crate::adapt::adapt(&mut img, stream);
                // The stream level was filtered before decoding; only
                // the frame's own blobs are left to check.
                if opts.strip_metadata || !opts.strip_blobs.is_empty() {
                    img.retain_frame_blobs(|b| opts.keeps(b));
                }
                img.set_timing(
                    stream_index,
                    info.time_base,
                    info.start_time.unwrap_or(0),
                    pts,
                    duration,
                );
                images.push(img);
            }
            // Audio / subtitle / vector frames have no place in an image.
            Ok(_) => {}
            Err(oxideav_core::Error::NeedMore) | Err(oxideav_core::Error::Eof) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
}

/// Some image crates register a codec and an extension but no
/// container (their decoder takes the whole file as one packet). The
/// gateway cannot open those through the registry yet — say so instead
/// of a bare "no format matched".
fn codec_only_hint(ctx: &RuntimeContext, ext: Option<&str>, msg: String) -> String {
    let Some(ext) = ext else { return msg };
    let name = ctx.containers.container_for_extension(ext).unwrap_or(ext);
    let id = oxideav_core::CodecId::new(name);
    if ctx.containers.demuxer_names().any(|n| n == name) || !ctx.codecs.has_decoder(&id) {
        return msg;
    }
    format!(
        "{msg}; '{ext}' is registered as codec '{name}' without a container demuxer, \
         which the gateway cannot open through the registry"
    )
}

/// Apply the delay rule documented on [`Image::delay`] to the pictures
/// of each stream, in decode order: own duration, else gap to the next
/// picture, else (last picture) the previous delay. A stream with a
/// single picture is a still: no delay, whatever duration the demuxer
/// stamped (JPEG's frame-rate tick, HEIF's `1`, …).
fn resolve_delays(images: &mut [Image], streams: usize) {
    for s in 0..streams {
        let idx: Vec<usize> = (0..images.len())
            .filter(|&i| images[i].stream() == s)
            .collect();
        if idx.len() < 2 {
            continue;
        }
        // A 1/1 time base is the convention for untimed multi-image
        // streams (HEIF bursts, EXR parts, ICER bands, TIFF pages): the
        // pictures are indexed, not scheduled, so they carry no delay —
        // a tick of one second would be an invention.
        let tb = images[idx[0]].time_base();
        if tb.0.num == tb.0.den {
            for &i in &idx {
                images[i].set_delay(None);
            }
            continue;
        }
        let mut prev: Option<std::time::Duration> = None;
        for (k, &i) in idx.iter().enumerate() {
            let tb = images[i].time_base();
            let (pts, dur) = images[i].raw_timing();
            let next_pts = idx.get(k + 1).and_then(|&j| images[j].raw_timing().0);
            let gap = match (pts, next_pts) {
                (Some(a), Some(b)) if b >= a => Some(b - a),
                _ => None,
            };
            // A positive duration is the delay. A zero one is a real
            // "show the next picture at once" (GIF89a §23.c.vii Delay
            // Time 0, APNG `delay_num` 0) when the timestamps agree (the
            // next picture starts at the same tick, or there is none);
            // a zero contradicted by a later timestamp says nothing and
            // the gap wins.
            let ticks = match dur {
                Some(d) if d > 0 => Some(d),
                Some(0) if gap.is_none_or(|g| g == 0) => Some(0),
                _ => gap.filter(|g| *g > 0),
            };
            let delay = ticks.and_then(|t| ticks_to_duration(t, tb)).or(prev);
            images[i].set_delay(delay);
            prev = delay;
        }
    }
}

/// `width × height` of a stream, saturating.
fn pixels_of(p: &oxideav_core::CodecParameters) -> u64 {
    u64::from(p.width.unwrap_or(0)) * u64::from(p.height.unwrap_or(0))
}

#[cfg(test)]
mod delay_tests {
    use super::*;
    use oxideav_core::TimeBase;

    fn pic(stream: usize, tb: TimeBase, pts: i64, dur: Option<i64>) -> Image {
        let mut img = Image::from_rgb8(1, 1, vec![0, 0, 0]).unwrap();
        img.set_timing(stream, tb, 0, Some(pts), dur);
        img
    }

    #[test]
    fn untimed_one_over_one_streams_have_no_delay() {
        let tb = TimeBase::new(1, 1);
        let mut imgs = vec![
            pic(0, tb, 0, Some(1)),
            pic(0, tb, 1, Some(1)),
            pic(0, tb, 2, Some(1)),
        ];
        resolve_delays(&mut imgs, 1);
        assert!(imgs.iter().all(|i| i.delay().is_none()));
    }

    #[test]
    fn timed_streams_keep_their_durations() {
        let tb = TimeBase::new(1, 1000);
        let mut imgs = vec![pic(0, tb, 0, Some(100)), pic(0, tb, 100, Some(250))];
        resolve_delays(&mut imgs, 1);
        assert_eq!(imgs[0].delay(), Some(std::time::Duration::from_millis(100)));
        assert_eq!(imgs[1].delay(), Some(std::time::Duration::from_millis(250)));
    }
}
