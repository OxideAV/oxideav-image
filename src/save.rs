//! Saving: encoder + muxer through the registries, by format name or
//! file extension.

use std::io::{Cursor, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::image::{Image, duration_to_ticks};
use crate::ladder;
use crate::layer::LayerRecord;
use crate::select::{self, HardwarePolicy, Side};
use oxideav_core::{
    BlobKind, CodecId, CodecImplementation, CodecParameters, ExecutionContext, Frame, MediaType,
    MetadataBlob, OptionField, Packet, PixelFormat, RuntimeContext, StreamInfo, TimeBase,
};

/// Knobs for [`encode`] / [`encode_frames`] / [`save`].
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct SaveOptions {
    /// Advisory quality `0..=100`, handed to the encoder as its
    /// `"quality"` option when its declared schema has one
    /// ([`encoder_options`]) and ignored otherwise — lossless encoders
    /// have no such knob and would reject an unknown option.
    pub quality: Option<u8>,
    /// Force the layout handed to the encoder. `None` tries the image's
    /// own layout first and then a ladder of common ones.
    pub pixel_format: Option<PixelFormat>,
    /// Force a codec id instead of the container's default.
    pub codec: Option<String>,
    /// Extra encoder options as `(name, value)` pairs, forwarded
    /// verbatim; names come from [`encoder_options`], and an encoder
    /// rejects names it does not declare.
    pub options: Vec<(String, String)>,
    /// Time base of the written stream and its packets. `None` picks
    /// milliseconds, except for containers whose muxer defines its own
    /// tick (APNG: 1/100 s).
    pub time_base: Option<TimeBase>,
    /// Delay used for a picture that carries none in a multi-picture
    /// encode (`None` = 100 ms).
    pub default_delay: Option<Duration>,
    /// Blobs written into the encoder's stream parameters on top of
    /// the pictures' own (README, *Metadata*): a blob here replaces
    /// every source blob of the same kind at both levels — the stream's
    /// and every picture's frame record (set an ICC profile, swap the
    /// XMP packet); other kinds pass through untouched.
    pub blobs: Vec<MetadataBlob>,
    /// Hand no source metadata to the target — neither the pictures'
    /// blobs (stream-level and per-picture) nor their container string
    /// metadata ([`Image::container_metadata`]). `blobs` and
    /// `container_metadata` below are still written. Default `false`.
    pub strip_metadata: bool,
    /// Source blob kinds withheld from the encoder when
    /// `strip_metadata` is off.
    pub strip_blobs: Vec<BlobKind>,
    /// Execution budget handed to every encoder the gateway creates
    /// (`Encoder::set_execution_context`, before the first frame), so
    /// budgeted codecs parallelise through the gateway. `None` (the
    /// default) is a caller-set `threads` encoder option when there is
    /// one, else the host's parallelism (`ExecutionContext::auto()`);
    /// `ExecutionContext::serial()` pins an encode to one worker. Where
    /// the encoder's declared option schema has a `threads` option the
    /// caller did not set, the budget is forwarded through it as well.
    pub execution: Option<ExecutionContext>,
    /// Number of times an animation plays, `0` = forever (the
    /// `Imagick::setImageIterations` count). `None` leaves the format's
    /// default. Handed to the format as its `loop_count` option — the
    /// encoder's when its declared schema has one, and the muxer's
    /// stream parameters — in the unit of that option: plays for APNG
    /// `num_plays` and WebP Loop Count; for a GIF the file's own field,
    /// the repeats after the first pass (NETSCAPE2.0: `1` play writes
    /// no looping block, `n` writes `n − 1`). The option rather than
    /// the muxer's `loop_count` metadata pair because the option means
    /// the same in every released `oxideav-gif`, while the pair counted
    /// repeats up to 0.0.17 and counts plays after it. A caller-set
    /// `loop_count` option wins.
    pub loop_count: Option<u32>,
    /// Container string metadata written on top of the first picture's
    /// own ([`Image::container_metadata`]): a pair here replaces every
    /// source pair under its key; other source keys pass through. The
    /// set reaches the muxer through `Muxer::set_metadata` before its
    /// header; what it carries and what it has no field for is in the
    /// [`Encoded`] report ([`encode_detailed`]).
    pub container_metadata: Vec<(String, String)>,
    /// Source string-metadata keys withheld from the target when
    /// `strip_metadata` is off.
    pub strip_metadata_keys: Vec<String>,
    /// Fail the encode (`Unsupported`, naming the keys) when the target
    /// cannot carry a string-metadata key it was handed, instead of
    /// reporting it in [`Encoded::metadata_dropped`]. Default `false`.
    pub strict_metadata: bool,
    /// The part hardware-accelerated encoders play when a codec has
    /// several registered implementations. The default,
    /// [`HardwarePolicy::SoftwareFirst`], encodes with a software
    /// implementation and turns to a hardware one only when no software
    /// implementation takes the pictures. [`HardwarePolicy`] has the
    /// order candidates are tried in, the fallback rule and the error
    /// reported when all of them fail. What [`resolve_target`] reports
    /// (accepted layouts, option schema) and the layout ladder describe
    /// the candidate tried first.
    pub hardware: HardwarePolicy,
}

impl SaveOptions {
    /// Choose the part hardware encoders play (see the `hardware`
    /// field).
    pub fn with_hardware(mut self, policy: HardwarePolicy) -> Self {
        self.hardware = policy;
        self
    }

    /// Add one container string-metadata pair (see the
    /// `container_metadata` field).
    pub fn with_container_metadata_entry(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.container_metadata.push((key.into(), value.into()));
        self
    }

    /// Replace the container string-metadata pairs set on the options.
    pub fn with_container_metadata(mut self, pairs: Vec<(String, String)>) -> Self {
        self.container_metadata = pairs;
        self
    }

    /// Withhold these source string-metadata keys from the target.
    pub fn with_stripped_metadata_keys<I, K>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = K>,
        K: Into<String>,
    {
        self.strip_metadata_keys = keys.into_iter().map(Into::into).collect();
        self
    }

    /// Fail instead of reporting when the target drops a string-metadata
    /// key (see the `strict_metadata` field).
    pub fn with_strict_metadata(mut self, strict: bool) -> Self {
        self.strict_metadata = strict;
        self
    }

    /// The container string metadata handed to the muxer for an encode
    /// whose first picture is `first`: its pairs minus the `loop_count`
    /// pair (that one is the animation's play count, written in the
    /// target's unit through `loop_count`), minus the strip rules,
    /// minus every key the options set — then the options' pairs.
    pub(crate) fn text_metadata(&self, first: &Image) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = if self.strip_metadata {
            Vec::new()
        } else {
            first
                .container_metadata()
                .iter()
                .filter(|(k, _)| {
                    k != LOOP_COUNT_KEY
                        && !self.strip_metadata_keys.iter().any(|s| s == k)
                        && !self.container_metadata.iter().any(|(o, _)| o == k)
                })
                .cloned()
                .collect()
        };
        out.extend(self.container_metadata.iter().cloned());
        out
    }

    /// Defaults everywhere.
    pub fn new() -> Self {
        Self::default()
    }

    /// Hand this execution budget to every encoder (see the field).
    pub fn with_execution_context(mut self, ctx: ExecutionContext) -> Self {
        self.execution = Some(ctx);
        self
    }

    /// Budget every encoder to at most `n` workers (`0` and `1` mean
    /// serial).
    pub fn with_threads(self, n: usize) -> Self {
        self.with_execution_context(ExecutionContext::with_threads(n))
    }

    /// Run every encoder single-threaded.
    pub fn serial(self) -> Self {
        self.with_execution_context(ExecutionContext::serial())
    }

    /// The budget encoders receive: the configured one; else a
    /// caller-set `threads` encoder option, so a codec that reads both
    /// channels hears one number; else the host's.
    pub fn execution_context(&self) -> ExecutionContext {
        self.execution
            .clone()
            .or_else(|| crate::open::threads_option(&self.options))
            .unwrap_or_else(ExecutionContext::auto)
    }

    /// Advisory quality `0..=100`.
    pub fn with_quality(mut self, q: u8) -> Self {
        self.quality = Some(q.min(100));
        self
    }

    /// Force the encoder's input layout.
    pub fn with_pixel_format(mut self, f: PixelFormat) -> Self {
        self.pixel_format = Some(f);
        self
    }

    /// Force a codec id.
    pub fn with_codec(mut self, codec: impl Into<String>) -> Self {
        self.codec = Some(codec.into());
        self
    }

    /// Add one encoder option.
    pub fn with_option(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.options.push((name.into(), value.into()));
        self
    }

    /// Plays of an animation, `0` = forever (see the field).
    pub fn with_loop_count(mut self, plays: u32) -> Self {
        self.loop_count = Some(plays);
        self
    }

    /// The `loop_count` option value for a target of `codec` /
    /// `container`, unless the caller set the option itself.
    pub(crate) fn loop_option(&self, codec: &CodecId, container: Option<&str>) -> Option<String> {
        let plays = self.loop_count?;
        if self.options.iter().any(|(k, _)| k == "loop_count") {
            return None;
        }
        // The one format whose option is not in plays (see the field).
        let gif = codec.as_str() == "gif" || container == Some("gif");
        Some(match (gif, plays) {
            (true, 0) => "0".to_string(),
            (true, 1) => "-1".to_string(),
            (true, n) => (n - 1).to_string(),
            (false, n) => n.to_string(),
        })
    }

    /// Time base for the written stream (see the field).
    pub fn with_time_base(mut self, tb: TimeBase) -> Self {
        self.time_base = Some(tb);
        self
    }

    /// Delay for pictures that carry none (see the field).
    pub fn with_default_delay(mut self, d: Duration) -> Self {
        self.default_delay = Some(d);
        self
    }

    /// Add a blob for the encoder's stream parameters (see the field).
    pub fn with_blob(mut self, blob: MetadataBlob) -> Self {
        self.blobs.push(blob);
        self
    }

    /// Replace the blobs for the encoder's stream parameters.
    pub fn with_blobs(mut self, blobs: Vec<MetadataBlob>) -> Self {
        self.blobs = blobs;
        self
    }

    /// Keep (`true`, the default) or withhold every source blob and
    /// source string-metadata pair.
    pub fn with_metadata(mut self, keep: bool) -> Self {
        self.strip_metadata = !keep;
        self
    }

    /// Withhold every source blob and string-metadata pair.
    pub fn without_metadata(self) -> Self {
        self.with_metadata(false)
    }

    /// Withhold these source blob kinds from the encoder.
    pub fn with_stripped_blobs<I, K>(mut self, kinds: I) -> Self
    where
        I: IntoIterator<Item = K>,
        K: Into<BlobKind>,
    {
        self.strip_blobs = kinds.into_iter().map(Into::into).collect();
        self
    }

    /// Whether a source blob reaches the encoder.
    fn keeps(&self, blob: &MetadataBlob) -> bool {
        !self.strip_metadata && !self.strip_blobs.iter().any(|k| blob.is(k))
    }

    /// The per-picture blobs handed to the encoder with `image`'s frame:
    /// the frame's own, minus the strip rules, minus every kind
    /// `self.blobs` sets — a blob set on the options is the one that
    /// gets written, at both levels, so no frame record carries a
    /// competing blob of its kind (a frame blob would override the
    /// stream blob on reopen).
    fn frame_blobs(&self, image: &Image) -> Vec<MetadataBlob> {
        image
            .frame_blobs()
            .iter()
            .filter(|b| self.keeps(b) && !self.blobs.iter().any(|o| o.kind == b.kind))
            .cloned()
            .collect()
    }

    /// The stream-level blobs of an encoder whose first picture is
    /// `first`: the picture's stream blobs — and, for a single-picture
    /// encode (`single`), its per-picture blobs ahead of them (frame
    /// wins by kind), since a still-format encoder reads the stream
    /// parameters — filtered by the strip rules, then `self.blobs`,
    /// each replacing the source blobs of its kind.
    fn stream_blobs(&self, first: &Image, single: bool) -> Vec<MetadataBlob> {
        let mut out: Vec<MetadataBlob> = if single {
            first.blobs().into_iter().cloned().collect()
        } else {
            first.stream_blobs().to_vec()
        };
        out.retain(|b| self.keeps(b));
        for b in &self.blobs {
            out.retain(|s| s.kind != b.kind);
        }
        out.extend(self.blobs.iter().cloned());
        out
    }
}

/// How a target carries metadata blobs, from
/// [`EncodeTarget::metadata_support`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MetadataSupport {
    /// The encoder declares nothing about blobs (no codec does today —
    /// the framework has no capability field for it). The gateway hands
    /// every blob through regardless: stream-level ones on the encoder's
    /// `CodecParameters::blobs`, per-picture ones on each frame's
    /// record. Whether the format embeds them is the encoder's.
    PassThrough,
    /// The encoder declares the kinds it writes; others are handed
    /// through but will not be embedded. Reserved for a framework
    /// capability declaration — never produced today.
    Declared(Vec<BlobKind>),
}

/// The demuxer metadata key holding an animation's loop count.
const LOOP_COUNT_KEY: &str = "loop_count";

/// What [`encode_detailed`] / [`save_detailed`] wrote: the file and how
/// the request landed.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Encoded {
    bytes: Vec<u8>,
    pixel_format: PixelFormat,
    metadata_written: Vec<String>,
    metadata_dropped: Vec<String>,
    layered: bool,
}

impl Encoded {
    /// `true` when the pictures were written as layers — each frame
    /// its own rectangle with its offset, disposal and blending
    /// ([`crate::LayerRecord`]) — rather than as full canvases: the
    /// list was layered and the encoder declared that it writes the
    /// record ([`encodes_layers`]).
    pub fn layered(&self) -> bool {
        self.layered
    }

    /// The encoded file.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The encoded file, by value.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The layout the encoder was handed (the rung of the ladder that
    /// was accepted): the pictures' own layout when the encoder declares
    /// it, else the conversion target.
    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }

    /// Container string-metadata keys the muxer stores
    /// (`Muxer::carries_metadata_key`), in request order, once each.
    pub fn metadata_written(&self) -> &[String] {
        &self.metadata_written
    }

    /// Container string-metadata keys the target has no field for —
    /// nothing was stored under them (a codec-only format, a muxer that
    /// carries no text, a fixed-field header without that key) — in
    /// request order, once each. Never silent: a caller that must not
    /// lose a key checks this, or sets
    /// [`SaveOptions::strict_metadata`].
    pub fn metadata_dropped(&self) -> &[String] {
        &self.metadata_dropped
    }

    /// Every container string-metadata key requested was stored.
    pub fn metadata_complete(&self) -> bool {
        self.metadata_dropped.is_empty()
    }
}

/// Distinct keys of `pairs`, first-appearance order.
fn distinct_keys(pairs: &[(String, String)]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for (k, _) in pairs {
        if !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    keys
}

/// Hand `pairs` to `muxer` (before its header): the keys it stores and
/// the keys it has no field for. A muxer answering `Unsupported`
/// carries no text at all; any other refusal is the encode's error.
fn route_text_metadata(
    muxer: &mut dyn oxideav_core::Muxer,
    pairs: &[(String, String)],
) -> Result<(Vec<String>, Vec<String>)> {
    let keys = distinct_keys(pairs);
    if keys.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    match muxer.set_metadata(pairs) {
        Ok(()) => Ok(keys
            .into_iter()
            .partition(|k| muxer.carries_metadata_key(k))),
        Err(oxideav_core::Error::Unsupported(_)) => Ok((Vec::new(), keys)),
        Err(e) => Err(e.into()),
    }
}

/// Default delay for a picture without one in a multi-picture encode.
pub const DEFAULT_DELAY: Duration = Duration::from_millis(100);

/// The option schema of the encoder [`encode`] would use for `format`
/// (with `SaveOptions::codec` honoured): the names
/// [`SaveOptions::with_option`] accepts, with kinds, defaults and help
/// text. Empty when the encoder declares none.
pub fn encoder_options(
    ctx: &RuntimeContext,
    format: &str,
    opts: &SaveOptions,
) -> Result<&'static [OptionField]> {
    Ok(resolve_target(ctx, format, opts)?.options())
}

/// Where [`encode`] / [`save`] would send a picture for `format` (a
/// registered container name or a file extension), resolved through the
/// registries without touching any pixels: the container (or that the
/// format is codec-only), the encoder, the layouts it declares and its
/// option schema. Consumers ask this before decoding a source they may
/// not be able to save.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct EncodeTarget {
    format: String,
    container: Option<String>,
    codec: CodecId,
    accepted: Vec<PixelFormat>,
    options: &'static [OptionField],
}

impl EncodeTarget {
    /// The format name as resolved (lower-case, no leading dot).
    pub fn format(&self) -> &str {
        &self.format
    }

    /// Registered name of the container whose muxer writes the file;
    /// `None` for a codec-only format (the encoder's single packet is
    /// the file).
    pub fn container(&self) -> Option<&str> {
        self.container.as_deref()
    }

    /// True when no muxer is involved (see [`container`](Self::container)).
    pub fn is_codec_only(&self) -> bool {
        self.container.is_none()
    }

    /// Id of the encoder [`encode`] would create.
    pub fn codec(&self) -> &str {
        self.codec.as_str()
    }

    /// The input layouts the encoder declares
    /// (`CodecCapabilities::accepted_pixel_formats`); empty when it
    /// declares none, in which case the ladder's fixed rungs apply.
    pub fn accepted_pixel_formats(&self) -> &[PixelFormat] {
        &self.accepted
    }

    /// The encoder's declared option schema (see [`encoder_options`]).
    pub fn options(&self) -> &'static [OptionField] {
        self.options
    }

    /// The layouts [`encode`] would offer the encoder for a picture in
    /// `src`, in order (README, *Pixel-format ladder*);
    /// `SaveOptions::pixel_format` reduces it to that one layout. The
    /// source's transparency is read from its layout; for a `Pal8`
    /// picture with a transparent palette entry use
    /// [`ladder_for`](Self::ladder_for), which ranks alpha rungs first.
    pub fn ladder(&self, src: PixelFormat, opts: &SaveOptions) -> Vec<PixelFormat> {
        match opts.pixel_format {
            Some(f) => vec![f],
            None => ladder::ladder(src, &self.accepted),
        }
    }

    /// [`ladder`](Self::ladder) for an actual picture: what [`encode`]
    /// tries for it, the picture's real transparency accounted for
    /// ([`Image::is_opaque`]: palette alpha counts, an alpha channel
    /// whose samples are all full does not — such a picture is offered
    /// the opaque layout of its model first).
    pub fn ladder_for(&self, image: &Image, opts: &SaveOptions) -> Vec<PixelFormat> {
        match opts.pixel_format {
            Some(f) => vec![f],
            None => {
                ladder::ladder_with_alpha(image.format(), image.has_transparency(), &self.accepted)
            }
        }
    }

    /// Of `keys` (container string-metadata keys), the ones the target
    /// has no field for — asked before any picture is decoded or
    /// encoded. A codec-only format drops every key. For a container the
    /// muxer is opened on a scratch sink with a 16×16 stream in each
    /// layout the encoder declares (or the ladder's fixed rungs) until
    /// one is accepted, and asked `Muxer::carries_metadata_key`; nothing
    /// is written. `None` when no such stream opens it (a muxer that
    /// needs the encoder's configuration record, say) — the
    /// [`Encoded`] report of [`encode_detailed`] is the answer then.
    pub fn metadata_keys_dropped(
        &self,
        ctx: &RuntimeContext,
        keys: &[&str],
    ) -> Option<Vec<String>> {
        let Some(container) = self.container.as_deref() else {
            return Some(keys.iter().map(|k| k.to_string()).collect());
        };
        let layouts: Vec<PixelFormat> = if self.accepted.is_empty() {
            ladder::ladder(PixelFormat::Rgb24, &[])
        } else {
            self.accepted.clone()
        };
        for f in layouts {
            let mut params = CodecParameters::video(self.codec.clone());
            params.width = Some(16);
            params.height = Some(16);
            params.pixel_format = Some(f);
            let stream = StreamInfo {
                index: 0,
                time_base: TimeBase::MILLIS,
                duration: None,
                start_time: Some(0),
                params,
            };
            if let Ok(muxer) = ctx.containers.open_muxer(
                container,
                Box::new(SharedCursor::default()),
                std::slice::from_ref(&stream),
            ) {
                let mut dropped: Vec<String> = Vec::new();
                for k in keys {
                    if !muxer.carries_metadata_key(k) && !dropped.iter().any(|d| d == k) {
                        dropped.push(k.to_string());
                    }
                }
                return Some(dropped);
            }
        }
        None
    }

    /// How the target carries metadata blobs. Always
    /// [`MetadataSupport::PassThrough`] today: every blob the pictures
    /// or [`SaveOptions::blobs`] carry reaches the encoder; the
    /// framework has no declaration of which kinds a format embeds.
    pub fn metadata_support(&self) -> MetadataSupport {
        MetadataSupport::PassThrough
    }
}

/// Resolve `format` the way [`encode`] does, without encoding: the
/// errors are the ones `encode` would return before looking at a
/// picture (`UnknownFormat` for a name or extension no muxer serves,
/// `Unsupported` when the container's codec — or
/// `SaveOptions::codec` — has no registered encoder).
pub fn resolve_target(
    ctx: &RuntimeContext,
    format: &str,
    opts: &SaveOptions,
) -> Result<EncodeTarget> {
    let target = resolve_format(ctx, format)?;
    let codec = codec_for(ctx, &target, opts);
    let Some(encoder) = preferred_encoder(ctx, &codec, opts) else {
        return Err(no_encoder(ctx, &codec, &target, opts));
    };
    let accepted = encoder.caps.accepted_pixel_formats.clone();
    let options = encoder.encoder_options_schema.unwrap_or(&[]);
    let (format, container) = match target {
        Target::Container { name, requested } => (requested, Some(name)),
        Target::CodecOnly(c) => (c, None),
    };
    Ok(EncodeTarget {
        format,
        container,
        codec,
        accepted,
        options,
    })
}

/// Whether [`encode`] / [`save`] can write `format` at all (a muxer or
/// codec-only encoder is registered for the name or extension). The
/// layout question is answered when encoding: see
/// [`EncodeTarget::ladder`].
pub fn can_encode(ctx: &RuntimeContext, format: &str) -> bool {
    resolve_target(ctx, format, &SaveOptions::default()).is_ok()
}

/// Whether [`open`](crate::open) can open a file of `format` (a
/// container name or file extension) at all: a demuxer is registered
/// for the container the name resolves to. Which codec the file's
/// streams carry is known only after the header parse, so this is the
/// container question, not the decoder one.
pub fn can_open(ctx: &RuntimeContext, format: &str) -> bool {
    support(ctx, format).can_open()
}

/// What the registries in `ctx` can do for a format name or file
/// extension, from [`support`]: the container it resolves to and which
/// halves are registered. The gateway's README used to hand-maintain
/// the list of *codec-only* formats (a codec and an extension but no
/// container); this is the registry's own answer, re-surveyed at test
/// time by consumers instead.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FormatSupport {
    format: String,
    container: Option<String>,
    demuxer: bool,
    muxer: bool,
    decoder: bool,
    encoder: bool,
}

impl FormatSupport {
    /// The name as resolved (lower-case, no leading dot).
    pub fn format(&self) -> &str {
        &self.format
    }

    /// The registered container the name or extension maps to (a
    /// demuxer or muxer of that name, or an extension registered for
    /// it); `None` when no container claims the name.
    pub fn container(&self) -> Option<&str> {
        self.container.as_deref()
    }

    /// A demuxer is registered for the container.
    pub fn has_demuxer(&self) -> bool {
        self.demuxer
    }

    /// A muxer is registered for the container.
    pub fn has_muxer(&self) -> bool {
        self.muxer
    }

    /// A decoder is registered for the codec the name denotes (the
    /// container's default codec, or the codec of that name).
    pub fn has_decoder(&self) -> bool {
        self.decoder
    }

    /// An encoder is registered for the codec the name denotes (or a
    /// `<name>_<variant>` family of them).
    pub fn has_encoder(&self) -> bool {
        self.encoder
    }

    /// [`open`](crate::open) can open it: see [`can_open`].
    pub fn can_open(&self) -> bool {
        self.demuxer
    }

    /// [`encode`] can write it: see [`can_encode`].
    pub fn can_save(&self) -> bool {
        self.muxer && self.encoder || self.is_codec_only() && self.encoder
    }

    /// A codec registered without any container: `encode` writes its
    /// single packet as the file, `open` cannot read it through the
    /// registry (`UnknownFormat` says so).
    pub fn is_codec_only(&self) -> bool {
        self.container.is_none() && (self.decoder || self.encoder)
    }

    /// Nothing registered claims the name.
    pub fn is_unknown(&self) -> bool {
        self.container.is_none() && !self.decoder && !self.encoder
    }
}

/// Ask the registries what they can do for `format` (a container name,
/// a file extension with or without the dot, or a codec id), without
/// touching any file.
pub fn support(ctx: &RuntimeContext, format: &str) -> FormatSupport {
    let lower = format.trim_start_matches('.').to_ascii_lowercase();
    let is_container = |n: &str| {
        ctx.containers.demuxer_names().any(|d| d == n)
            || ctx.containers.muxer_names().any(|m| m == n)
    };
    let container: Option<String> = if is_container(&lower) {
        Some(lower.clone())
    } else {
        ctx.containers
            .container_for_extension(&lower)
            .filter(|n| is_container(n))
            .map(str::to_string)
    };
    let (demuxer, muxer) = match &container {
        Some(c) => (
            ctx.containers.demuxer_names().any(|d| d == c),
            ctx.containers.muxer_names().any(|m| m == c),
        ),
        None => (false, false),
    };
    // The codec the name denotes: through the container's default
    // (the requested-name rule included), else the name itself.
    let codec = match &container {
        Some(c) => default_codec_for_container(ctx, c, &lower, &SaveOptions::default()),
        None => ctx
            .containers
            .container_for_extension(&lower)
            .map(str::to_string)
            .unwrap_or_else(|| lower.clone()),
    };
    let id = CodecId::new(codec.as_str());
    let decoder = ctx.codecs.has_decoder(&id);
    let encoder = ctx.codecs.has_encoder(&id) || !prefixed_encoders(ctx, &codec).is_empty();
    FormatSupport {
        format: lower,
        container,
        demuxer,
        muxer,
        decoder,
        encoder,
    }
}

/// The codec ids a file of `container` (asked for as `requested`) is
/// expected to carry: the codec named like the container and the one
/// an encode would pick for it.
pub(crate) fn container_codecs(
    ctx: &RuntimeContext,
    container: &str,
    requested: &str,
) -> Vec<CodecId> {
    let picked = default_codec_for_container(ctx, container, requested, &SaveOptions::default());
    let mut ids = vec![CodecId::new(container)];
    if picked != container {
        ids.push(CodecId::new(picked.as_str()));
    }
    ids
}

/// Of `names`, the ones that are codec-only in `ctx`
/// ([`FormatSupport::is_codec_only`]), in the order given.
pub fn codec_only_formats<'a>(
    ctx: &RuntimeContext,
    names: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    names
        .into_iter()
        .filter(|n| support(ctx, n).is_codec_only())
        .map(|n| n.trim_start_matches('.').to_ascii_lowercase())
        .collect()
}

/// The codec [`encode`] uses for a resolved target.
fn codec_for(ctx: &RuntimeContext, target: &Target, opts: &SaveOptions) -> CodecId {
    CodecId::new(match (&opts.codec, target) {
        (Some(c), _) => c.clone(),
        (None, Target::Container { name, requested }) => {
            default_codec_for_container(ctx, name, requested, opts)
        }
        (None, Target::CodecOnly(id)) => {
            if ctx.codecs.has_encoder(&CodecId::new(id)) {
                id.clone()
            } else {
                pick_prefixed_encoder(ctx, id, opts).unwrap_or_else(|| id.clone())
            }
        }
    })
}

/// Encoder ids of the form `<name>_<variant>`, sorted.
fn prefixed_encoders(ctx: &RuntimeContext, name: &str) -> Vec<String> {
    let prefix = format!("{name}_");
    let mut v: Vec<String> = ctx
        .codecs
        .encoder_ids()
        .filter(|id| id.as_str().starts_with(&prefix))
        .map(|id| id.as_str().to_string())
        .collect();
    v.sort();
    v
}

/// Among `<name>_*` encoders: the lossless one unless a quality was
/// asked for (then a lossy one), else the first by name.
fn pick_prefixed_encoder(ctx: &RuntimeContext, name: &str, opts: &SaveOptions) -> Option<String> {
    let ids = prefixed_encoders(ctx, name);
    let want_lossy = opts.quality.is_some();
    let flagged = ids.iter().find(|id| {
        ctx.codecs
            .implementations(&CodecId::new(id.as_str()))
            .iter()
            .any(|i| {
                i.make_encoder.is_some()
                    && if want_lossy {
                        i.caps.lossy && !i.caps.lossless
                    } else {
                        i.caps.lossless
                    }
            })
    });
    flagged.or(ids.first()).cloned()
}

/// Encode one picture as `format` (a registered container name or a
/// file extension such as `"png"`, `"jpg"`, `"heic"`).
pub fn encode(
    ctx: &RuntimeContext,
    image: &Image,
    format: &str,
    opts: &SaveOptions,
) -> Result<Vec<u8>> {
    encode_frames(ctx, std::slice::from_ref(image), format, opts)
}

/// Encode several pictures into one file (animation, burst, sequence or
/// pages, as the container defines).
///
/// Geometry: pictures of one size share an output stream; every
/// distinct size (in first-appearance order) is a further stream of
/// its own, which a multi-geometry container (ICO entries, EXR parts)
/// accepts and a single-geometry one refuses — the refusal is
/// `Unsupported` naming the geometries, never a resize. A codec-only
/// format (one packet, no muxer) refuses mixed geometries the same way.
///
/// Mid-stream shape changes (a sequence whose size or layout changes,
/// as an opened file whose decoder announced a `Frame::StreamParams`
/// event hands out): no encoder ever sees its input shape change. The
/// layout is one per encode — the first picture's ladder rung (any
/// picture's transparency counted), every picture converted to it —
/// and a change of size is a further stream as above. The gateway
/// never sends `Frame::StreamParams` to an encoder.
///
/// Timing: every picture's [`Image::delay`] (or
/// [`SaveOptions::default_delay`]) is rescaled to the stream time base
/// ([`SaveOptions::time_base`], default milliseconds; 1/100 s for
/// `png`, the APNG delay unit); frame `pts` are the cumulative delays
/// within each stream. When the encoder returns exactly one packet per
/// picture, the gateway stamps `pts` / `dts` / `duration` / `time_base`
/// on the packets so that `decode(encode_frames(..))` reports the same
/// delays regardless of what the codec did with the frame `pts`;
/// otherwise the encoder's packet timing is kept.
pub fn encode_frames(
    ctx: &RuntimeContext,
    images: &[Image],
    format: &str,
    opts: &SaveOptions,
) -> Result<Vec<u8>> {
    encode_detailed(ctx, images, format, opts).map(Encoded::into_bytes)
}

/// [`encode_frames`] with the report of what was written: the layout
/// the encoder accepted and the container string-metadata keys the
/// target stored or had no field for ([`Encoded`]).
///
/// String metadata: the first picture's
/// [`container_metadata`](Image::container_metadata) (an opened file's
/// pairs) with [`SaveOptions::container_metadata`] on top, handed to the
/// muxer through `Muxer::set_metadata` before its header. Keys the
/// muxer does not carry — and every key, for a codec-only format — are
/// listed in [`Encoded::metadata_dropped`] (or fail the encode under
/// [`SaveOptions::strict_metadata`]). Blobs (ICC / Exif / XMP / …) keep
/// their own path (README, *Metadata*). A multi-picture encode with no
/// [`SaveOptions::loop_count`] writes the first picture's
/// [`loop_count`](Image::loop_count).
pub fn encode_detailed(
    ctx: &RuntimeContext,
    images: &[Image],
    format: &str,
    opts: &SaveOptions,
) -> Result<Encoded> {
    if images.is_empty() {
        return Err(Error::invalid("encode_frames: no image"));
    }
    // An animation keeps its source's play count unless the caller
    // chose one.
    let inherited;
    let opts = match (opts.loop_count, images[0].loop_count()) {
        (None, Some(plays)) if images.len() > 1 => {
            inherited = opts.clone().with_loop_count(plays);
            &inherited
        }
        _ => opts,
    };
    let target = resolve_format(ctx, format)?;
    let codec_id = codec_for(ctx, &target, opts);
    if preferred_encoder(ctx, &codec_id, opts).is_none() {
        return Err(no_encoder(ctx, &codec_id, &target, opts));
    }
    // A layered list (sub-rectangle frames, or frames that dispose
    // their rectangle) goes out as layers — each frame with its
    // `LayerRecord` — when the encoder declares that it writes the
    // record and the list keeps one canvas; else as it is displayed,
    // every frame its full canvas.
    let prepared;
    let (images, layered) = if crate::layer::is_layered(images) {
        if encoder_takes_layers(ctx, &codec_id, opts) && crate::layer::one_canvas(images) {
            prepared = crate::layers::clip_to_canvas(images)?;
            (prepared.as_slice(), true)
        } else {
            prepared = crate::layers::coalesce(images)?;
            (prepared.as_slice(), false)
        }
    } else {
        (images, false)
    };

    let groups = if layered {
        let (width, height) = images[0].canvas_size();
        vec![Group {
            width,
            height,
            members: (0..images.len()).collect(),
            layered: true,
        }]
    } else {
        group_by_geometry(images)
    };
    if groups.len() > 1 && matches!(target, Target::CodecOnly(_)) {
        return Err(Error::unsupported(format!(
            "{target} writes one picture geometry per file; {} were given ({})",
            groups.len(),
            geometries(&groups)
        )));
    }

    let candidates = candidates(ctx, &codec_id, images, opts);
    let mut first_err: Option<Error> = None;
    let mut same = true;
    let mut attempts: Vec<String> = Vec::new();
    let text = opts.text_metadata(&images[0]);
    for dst in candidates {
        match encode_attempt(ctx, images, &groups, &target, &codec_id, dst, &text, opts) {
            Ok(mut done) => {
                done.layered = layered;
                return Ok(done);
            }
            // The target refused the metadata itself: no other layout
            // changes that.
            Err(Attempt::Fatal(e)) => return Err(e),
            Err(Attempt::Layout(e)) => {
                let text = e.to_string();
                if let Some(f) = &first_err {
                    same &= f.to_string() == text;
                }
                attempts.push(format!("{dst:?}: {text}"));
                first_err.get_or_insert(e);
            }
        }
    }
    let first_err = first_err.unwrap_or_else(|| Error::unsupported("no input layout to try"));
    if same {
        // One cause, whatever the layout (unknown option, muxer refusing
        // the stream, …): keep it as is.
        return Err(first_err);
    }
    // Every layout of the ladder failed differently: say what each hit.
    Err(Error::unsupported(format!(
        "no input layout was accepted by encoder '{codec_id}' + {target} — {}",
        attempts.join("; ")
    )))
}

/// Pictures sharing one geometry: one output stream each.
struct Group {
    width: u32,
    height: u32,
    /// Indices into the picture slice, in order.
    members: Vec<usize>,
    /// The pictures are layers of a `width × height` canvas, each sent
    /// with its [`LayerRecord`], rather than pictures of that size.
    layered: bool,
}

/// One group per distinct `(width, height)`, in first-appearance order.
fn group_by_geometry(images: &[Image]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (i, img) in images.iter().enumerate() {
        let (w, h) = (img.width(), img.height());
        match groups.iter_mut().find(|g| g.width == w && g.height == h) {
            Some(g) => g.members.push(i),
            None => groups.push(Group {
                width: w,
                height: h,
                members: vec![i],
                layered: false,
            }),
        }
    }
    groups
}

fn geometries(groups: &[Group]) -> String {
    groups
        .iter()
        .map(|g| format!("{}x{}", g.width, g.height))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Encode one picture and write it to `path`; the extension picks the
/// format.
pub fn save(
    ctx: &RuntimeContext,
    image: &Image,
    path: impl AsRef<Path>,
    opts: &SaveOptions,
) -> Result<()> {
    let path = path.as_ref();
    let ext = path.extension().and_then(|e| e.to_str()).ok_or_else(|| {
        Error::UnknownFormat(format!(
            "'{}' has no extension to derive a format from",
            path.display()
        ))
    })?;
    let bytes = encode(ctx, image, ext, opts)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// [`save`] for one or more pictures, with the [`encode_detailed`]
/// report; the extension picks the format.
pub fn save_detailed(
    ctx: &RuntimeContext,
    images: &[Image],
    path: impl AsRef<Path>,
    opts: &SaveOptions,
) -> Result<Encoded> {
    let path = path.as_ref();
    let ext = path.extension().and_then(|e| e.to_str()).ok_or_else(|| {
        Error::UnknownFormat(format!(
            "'{}' has no extension to derive a format from",
            path.display()
        ))
    })?;
    let done = encode_detailed(ctx, images, ext, opts)?;
    std::fs::write(path, done.bytes())?;
    Ok(done)
}

/// Where the encoded packets go.
#[derive(Clone, Debug)]
enum Target {
    /// A registered container with a muxer. `requested` is the format
    /// name as asked (lower-cased, dot-stripped): a container serving
    /// several brands through several extensions (`heic` / `avif` /
    /// `heif` on one muxer) picks its codec from it.
    Container { name: String, requested: String },
    /// A codec registered without any container: its encoder writes the
    /// whole file as one packet (qoi, webp, gif, avif, exr, … register
    /// this way).
    CodecOnly(String),
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Container { name, requested } if name == requested => {
                write!(f, "container '{name}'")
            }
            Target::Container { name, requested } => {
                write!(f, "container '{name}' (from '{requested}')")
            }
            Target::CodecOnly(c) => write!(f, "codec-only format '{c}'"),
        }
    }
}

/// Map a format name or extension onto a registered container that
/// has a muxer, or onto a codec that stands alone.
fn resolve_format(ctx: &RuntimeContext, format: &str) -> Result<Target> {
    let lower = format.trim_start_matches('.').to_ascii_lowercase();
    if ctx.containers.muxer_names().any(|n| n == lower) {
        return Ok(Target::Container {
            name: lower.clone(),
            requested: lower,
        });
    }
    let by_ext = ctx.containers.container_for_extension(&lower);
    if let Some(name) = by_ext
        && ctx.containers.muxer_names().any(|n| n == name)
    {
        return Ok(Target::Container {
            name: name.to_string(),
            requested: lower,
        });
    }
    // A codec registered without a container: the format's crate hands
    // whole files to its codec, so the encoder's packet is the file.
    // The encoder may be the codec itself (`qoi`) or a prefixed
    // variant (`webp` decodes, `webp_vp8l` / `webp_vp8` encode).
    for name in by_ext.into_iter().chain(std::iter::once(lower.as_str())) {
        if ctx.containers.demuxer_names().any(|n| n == name) {
            continue;
        }
        if ctx.codecs.has_encoder(&CodecId::new(name)) || !prefixed_encoders(ctx, name).is_empty() {
            return Ok(Target::CodecOnly(name.to_string()));
        }
    }
    if let Some(name) = by_ext {
        return Err(Error::UnknownFormat(format!(
            "container '{name}' (from '{format}') has no registered muxer"
        )));
    }
    Err(Error::UnknownFormat(format!(
        "no registered container matches '{format}'"
    )))
}

/// The payload codec a container carries by default: a registered
/// encoder named like the requested format when the request was a
/// brand or extension of a multi-codec container (`avif` on the heif
/// muxer → codec `avif`; `heic` / `heif` → `heif`); else the few
/// containers whose codec is named differently (when that encoder is
/// registered); else the codec of the same name (png, bmp, tiff, heif,
/// …).
fn default_codec_for_container(
    ctx: &RuntimeContext,
    container: &str,
    requested: &str,
    opts: &SaveOptions,
) -> String {
    // The requested name picks the codec when an encoder of that name
    // exists on the resolved container (ruling, round 476): the brand
    // asked for must not be lost to the container's default codec.
    if requested != container && ctx.codecs.has_encoder(&CodecId::new(requested)) {
        return requested.to_string();
    }
    let known = match container {
        "jpeg" | "jpg" | "mjpeg" | "mjpeg-raw" => Some("mjpeg"),
        "jp2" | "jph" => Some("jpeg2000"),
        "jxs" => Some("jpegxs"),
        "dcx" => Some("pcx"),
        "ani" | "cur" => Some("ico"),
        "svgz" => Some("svg"),
        "y4m" => Some("rawvideo"),
        other if other.starts_with("iff_") => Some("ilbm"),
        _ => None,
    };
    match known {
        // A tag-only `jpeg` id from another crate must not shadow mjpeg.
        Some(c) if ctx.codecs.has_encoder(&CodecId::new(c)) => c.to_string(),
        // No encoder named like the container: a `<container>_<variant>`
        // family (webp → webp_vp8l / webp_vp8) picks lossless unless a
        // quality was asked for.
        _ if !ctx.codecs.has_encoder(&CodecId::new(container)) => {
            pick_prefixed_encoder(ctx, container, opts).unwrap_or_else(|| container.to_string())
        }
        _ => container.to_string(),
    }
}

/// Encoder input layouts to try, in order: the forced one, else the
/// ladder of [`crate::ladder`] for the first picture's layout and the
/// pictures' real transparency — any picture's (palette alpha included,
/// an all-opaque alpha channel excluded), so an animation whose first
/// frame is opaque keeps the alpha a later frame needs — and the
/// encoder's declared accepted set.
fn candidates(
    ctx: &RuntimeContext,
    codec_id: &CodecId,
    images: &[Image],
    opts: &SaveOptions,
) -> Vec<PixelFormat> {
    if let Some(f) = opts.pixel_format {
        return vec![f];
    }
    let transparent = images.iter().any(Image::has_transparency);
    ladder::ladder_with_alpha(
        images[0].format(),
        transparent,
        &declared_formats(ctx, codec_id, opts),
    )
}

/// The encoder implementation tried first for `codec_id` under the
/// options' hardware policy: the one whose declarations the gateway
/// plans a save from.
fn preferred_encoder<'r>(
    ctx: &'r RuntimeContext,
    codec_id: &CodecId,
    opts: &SaveOptions,
) -> Option<&'r CodecImplementation> {
    select::preferred(&ctx.codecs, codec_id, opts.hardware, Side::Encode)
}

/// Why `codec_id` has no encoder candidate: none registered, or none
/// the hardware policy admits.
fn no_encoder(
    ctx: &RuntimeContext,
    codec_id: &CodecId,
    target: &Target,
    opts: &SaveOptions,
) -> Error {
    if ctx.codecs.has_encoder(codec_id) {
        return Error::unsupported(format!(
            "{} ({target})",
            match select::excluded(codec_id, opts.hardware, Side::Encode) {
                oxideav_core::Error::Unsupported(msg) => msg,
                other => other.to_string(),
            }
        ));
    }
    Error::unsupported(format!(
        "no registered encoder for codec '{codec_id}' ({target})"
    ))
}

/// The accepted input layouts the preferred encoder of `codec_id`
/// declares (empty = undeclared).
fn declared_formats(
    ctx: &RuntimeContext,
    codec_id: &CodecId,
    opts: &SaveOptions,
) -> Vec<PixelFormat> {
    preferred_encoder(ctx, codec_id, opts)
        .map(|i| i.caps.accepted_pixel_formats.clone())
        .unwrap_or_default()
}

/// Why an [`encode_attempt`] failed: something the layout may explain
/// (the next rung is tried), or a refusal no layout changes (the
/// container string metadata), returned as is.
enum Attempt {
    Layout(Error),
    Fatal(Error),
}

impl From<Error> for Attempt {
    fn from(e: Error) -> Self {
        Attempt::Layout(e)
    }
}

impl From<oxideav_core::Error> for Attempt {
    fn from(e: oxideav_core::Error) -> Self {
        Attempt::Layout(e.into())
    }
}

/// One attempt in a fixed layout: convert every picture, encode each
/// geometry group on its own encoder, mux into memory with `text` as
/// the container string metadata.
#[allow(clippy::too_many_arguments)]
fn encode_attempt(
    ctx: &RuntimeContext,
    images: &[Image],
    groups: &[Group],
    target: &Target,
    codec_id: &CodecId,
    dst: PixelFormat,
    text: &[(String, String)],
    opts: &SaveOptions,
) -> std::result::Result<Encoded, Attempt> {
    let strict = |dropped: &[String], what: &str| -> std::result::Result<(), Attempt> {
        if opts.strict_metadata && !dropped.is_empty() {
            return Err(Attempt::Fatal(Error::unsupported(format!(
                "{what} cannot carry container metadata key(s) {} (strict metadata)",
                dropped.join(", ")
            ))));
        }
        Ok(())
    };
    if matches!(target, Target::CodecOnly(_)) {
        // No muxer: nothing can hold the text — refuse before encoding.
        strict(&distinct_keys(text), &target.to_string())?;
    }
    let time_base = opts.time_base.unwrap_or_else(|| match target {
        // The APNG muxer reads `duration` in its 1/100 s delay unit.
        Target::Container { name, .. } if name == "png" || name == "apng" => TimeBase::new(1, 100),
        _ => TimeBase::MILLIS,
    });
    let default_delay = opts.default_delay.unwrap_or(DEFAULT_DELAY);

    let mut streams: Vec<StreamInfo> = Vec::with_capacity(groups.len());
    let mut per_group: Vec<Vec<Packet>> = Vec::with_capacity(groups.len());
    for (gi, g) in groups.iter().enumerate() {
        let (packets, out_params, total) = encode_group(
            ctx,
            images,
            g,
            gi as u32,
            codec_id,
            dst,
            matches!(target, Target::Container { .. }),
            time_base,
            default_delay,
            opts,
        )?;
        let mut out_params = out_params;
        if let Target::Container { name, .. } = target
            && let Some(v) = opts.loop_option(codec_id, Some(name))
        {
            // The muxer writes the animation-level loop field.
            out_params.options = out_params.options.set("loop_count", v);
        }
        streams.push(StreamInfo {
            index: gi as u32,
            time_base,
            duration: Some(total),
            start_time: Some(0),
            params: out_params,
        });
        per_group.push(packets);
    }

    let container = match target {
        Target::Container { name, .. } => name.as_str(),
        Target::CodecOnly(id) => {
            // `encode_frames` admits one group here.
            let mut packets = per_group.pop().unwrap_or_default();
            if packets.len() != 1 {
                return Err(Attempt::Layout(Error::unsupported(format!(
                    "codec-only format '{id}' produced {} packets for {} picture(s); \
                     only a single-packet file can be written without a muxer",
                    packets.len(),
                    images.len()
                ))));
            }
            return Ok(Encoded {
                bytes: packets.pop().map(|p| p.data).unwrap_or_default(),
                pixel_format: dst,
                metadata_written: Vec::new(),
                metadata_dropped: distinct_keys(text),
                layered: false,
            });
        }
    };

    // Packet order: the pictures' own order when every group produced
    // one packet per picture, else group by group.
    let one_each = groups
        .iter()
        .zip(&per_group)
        .all(|(g, p)| g.members.len() == p.len());
    let packets: Vec<Packet> = if one_each {
        let mut indexed: Vec<(usize, Packet)> = groups
            .iter()
            .zip(per_group)
            .flat_map(|(g, p)| g.members.iter().copied().zip(p))
            .collect();
        indexed.sort_by_key(|(i, _)| *i);
        indexed.into_iter().map(|(_, p)| p).collect()
    } else {
        per_group.into_iter().flatten().collect()
    };

    // A muxer that takes one geometry refuses the stream set: say which
    // geometries were asked for instead of handing its error through.
    let multi = |e: oxideav_core::Error| {
        if groups.len() > 1 {
            Error::unsupported(format!(
                "container '{container}' refused {} picture geometries ({}): {e}",
                groups.len(),
                geometries(groups)
            ))
        } else {
            Error::Core(e)
        }
    };
    let sink = SharedCursor::default();
    let mut muxer = ctx
        .containers
        .open_muxer(container, Box::new(sink.clone()), &streams)
        .map_err(multi)?;
    let (metadata_written, metadata_dropped) =
        route_text_metadata(muxer.as_mut(), text).map_err(Attempt::Fatal)?;
    strict(&metadata_dropped, &format!("container '{container}'"))?;
    muxer.write_header().map_err(multi)?;
    for pkt in &packets {
        muxer.write_packet(pkt).map_err(multi)?;
    }
    muxer.write_trailer().map_err(multi)?;
    drop(muxer);
    let bytes = sink.into_bytes();
    if bytes.is_empty() {
        return Err(Attempt::Layout(Error::unsupported(format!(
            "muxer '{container}' wrote no bytes"
        ))));
    }
    Ok(Encoded {
        bytes,
        pixel_format: dst,
        metadata_written,
        metadata_dropped,
        layered: false,
    })
}

/// Encoder parameters for one geometry group in layout `dst`
/// (`single`: the whole encode is one picture), before the options an
/// implementation's schema decides ([`declared_options`]).
fn encoder_params(
    codec_id: &CodecId,
    group: &Group,
    first: &Image,
    single: bool,
    dst: PixelFormat,
    opts: &SaveOptions,
) -> CodecParameters {
    let mut params = CodecParameters::video(codec_id.clone());
    params.width = Some(group.width);
    params.height = Some(group.height);
    params.pixel_format = Some(dst);
    if let Some(sig) = first.color_signal() {
        params.color_signal = sig;
    }
    params.blobs = opts.stream_blobs(first, single);
    params
}

/// `base` with the options for encoder implementation `imp`: the
/// gateway's own knobs where its schema declares them, then the
/// caller's, verbatim.
fn declared_options(
    imp: &CodecImplementation,
    base: &CodecParameters,
    opts: &SaveOptions,
) -> CodecParameters {
    let mut params = base.clone();
    let declares = |name: &str| {
        imp.encoder_options_schema
            .is_some_and(|schema| schema.iter().any(|f| f.name == name))
    };
    if let Some(q) = opts.quality
        && declares("quality")
    {
        params.options = params.options.set("quality", q.to_string());
    }
    // The budget travels as the `threads` option too, where the encoder
    // declares one and the caller set none.
    if declares("threads") && !opts.options.iter().any(|(k, _)| k == "threads") {
        params.options = params
            .options
            .set("threads", opts.execution_context().threads.to_string());
    }
    if declares("loop_count")
        && let Some(v) = opts.loop_option(&params.codec_id, None)
    {
        params.options = params.options.set("loop_count", v);
    }
    for (k, v) in &opts.options {
        params.options = params.options.set(k.clone(), v.clone());
    }
    params
}

/// Why one encoder implementation did not encode a group.
enum GroupFailure {
    /// The implementation refused — at construction, or with an error
    /// before it produced a packet: the next candidate starts over.
    Encoder(Error),
    /// Not the implementation's doing (a conversion, a picture of the
    /// wrong shape) or an error after output: no other candidate is
    /// tried.
    Final(Error),
}

/// How much a failed encode says about the pictures: lower wins the
/// verdict (see [`HardwarePolicy`]).
fn failure_rank(e: &Error) -> u8 {
    match e {
        Error::Core(e) => select::core_rank(e),
        Error::InvalidData(_) => 0,
        Error::Unsupported(_) | Error::UnknownFormat(_) => 2,
        _ => 1,
    }
}

/// Encode the pictures of one group: the packets (stamped with
/// `stream_index` and, when there is one per picture, with this
/// group's timing), the encoder's output parameters and the group's
/// total duration in ticks.
///
/// The codec's encoder implementations are tried in the order of the
/// options' [`HardwarePolicy`]; one that refuses before it produced a
/// packet is replaced by the next, which starts over on the same
/// pictures.
#[allow(clippy::too_many_arguments)]
fn encode_group(
    ctx: &RuntimeContext,
    images: &[Image],
    group: &Group,
    stream_index: u32,
    codec_id: &CodecId,
    dst: PixelFormat,
    has_muxer: bool,
    time_base: TimeBase,
    default_delay: Duration,
    opts: &SaveOptions,
) -> Result<(Vec<Packet>, CodecParameters, i64)> {
    let base = encoder_params(
        codec_id,
        group,
        &images[group.members[0]],
        images.len() == 1,
        dst,
        opts,
    );
    let candidates = select::ranked(
        &ctx.codecs,
        codec_id,
        Some(&base),
        opts.hardware,
        Side::Encode,
    );
    let mut failures: Vec<(bool, Error)> = Vec::new();
    for imp in candidates {
        let params = declared_options(imp, &base, opts);
        match encode_group_on(
            imp,
            images,
            group,
            stream_index,
            &params,
            has_muxer,
            time_base,
            default_delay,
            opts,
        ) {
            Ok(done) => return Ok(done),
            Err(GroupFailure::Encoder(e)) => failures.push((imp.caps.hardware_accelerated, e)),
            Err(GroupFailure::Final(e)) => return Err(e),
        }
    }
    Err(select::verdict(failures, failure_rank).unwrap_or_else(|| {
        Error::unsupported(format!("no registered encoder for codec '{codec_id}'"))
    }))
}

/// [`encode_group`] on one encoder implementation.
#[allow(clippy::too_many_arguments)]
fn encode_group_on(
    imp: &CodecImplementation,
    images: &[Image],
    group: &Group,
    stream_index: u32,
    params: &CodecParameters,
    has_muxer: bool,
    time_base: TimeBase,
    default_delay: Duration,
    opts: &SaveOptions,
) -> std::result::Result<(Vec<Packet>, CodecParameters, i64), GroupFailure> {
    use GroupFailure::{Encoder as Refused, Final};
    let codec_id = &params.codec_id;
    let dst = params.pixel_format.unwrap_or(PixelFormat::Rgba);
    let n = group.members.len();
    let execution = opts.execution_context();
    let make = |params: &CodecParameters| -> oxideav_core::Result<Box<dyn oxideav_core::Encoder>> {
        let Some(factory) = imp.make_encoder else {
            return Err(oxideav_core::Error::CodecNotFound(format!(
                "'{}' has no encoder",
                imp.caps.implementation
            )));
        };
        let mut enc = factory(params)?;
        enc.set_execution_context(&execution);
        Ok(enc)
    };
    let mut encoder = make(params).map_err(|e| Refused(e.into()))?;
    let mut packets: Vec<Packet> = Vec::new();
    // An encoder error is the implementation's refusal until a packet
    // has come out of it.
    let fault = |e: oxideav_core::Error, packets: &[Packet]| {
        if packets.is_empty() {
            Refused(e.into())
        } else {
            Final(e.into())
        }
    };
    let mut pts: i64 = 0;
    let mut ticks: Vec<(i64, i64)> = Vec::with_capacity(n);
    for &i in &group.members {
        let img = &images[i];
        let converted = img.to_format(dst).map_err(Final)?;
        same_shape(&converted, group, dst, i).map_err(Final)?;
        let (mut frame, _) = converted.into_video_frame();
        frame.set_blobs(frame_blobs(img, group, opts));
        frame.pts = Some(pts);
        let delay = if images.len() == 1 {
            img.delay().unwrap_or(Duration::ZERO)
        } else {
            img.delay().unwrap_or(default_delay)
        };
        let d = duration_to_ticks(delay, time_base);
        ticks.push((pts, d));
        pts += d;
        encoder
            .send_frame(&Frame::Video(frame))
            .map_err(|e| fault(e, &packets))?;
        drain_packets_between_frames(encoder.as_mut(), &mut packets);
    }
    encoder.flush().map_err(|e| fault(e, &packets))?;
    // Fails only while nothing has come out.
    drain_packets(encoder.as_mut(), &mut packets).map_err(Refused)?;
    if packets.is_empty() {
        return Err(Refused(Error::unsupported(format!(
            "encoder '{codec_id}' produced no packets for {dst:?} input"
        ))));
    }
    if packets.len() == 1 && n > 1 && has_muxer {
        // The encoder folded every picture into one packet (png writes
        // an APNG itself with a uniform delay). Containers whose muxer
        // assembles the multi-picture file from one packet per picture
        // need exactly that, so encode each picture on its own encoder
        // and let the muxer do the assembly with our timing.
        packets.clear();
        for &i in &group.members {
            let mut enc = make(params).map_err(|e| Final(e.into()))?;
            let (mut frame, _) = images[i].to_format(dst).map_err(Final)?.into_video_frame();
            frame.set_blobs(frame_blobs(&images[i], group, opts));
            frame.pts = Some(0);
            enc.send_frame(&Frame::Video(frame))
                .map_err(|e| Final(e.into()))?;
            enc.flush().map_err(|e| Final(e.into()))?;
            let before = packets.len();
            drain_packets(enc.as_mut(), &mut packets).map_err(Final)?;
            if packets.len() != before + 1 {
                return Err(Final(Error::unsupported(format!(
                    "encoder '{codec_id}' produced {} packet(s) for one picture",
                    packets.len() - before
                ))));
            }
        }
    }
    if packets.len() == n {
        for (pkt, (p, d)) in packets.iter_mut().zip(&ticks) {
            pkt.time_base = time_base;
            pkt.pts = Some(*p);
            pkt.dts = Some(*p);
            pkt.duration = (*d > 0 || images.len() > 1).then_some(*d);
        }
    }
    for pkt in &mut packets {
        pkt.stream_index = stream_index;
    }
    let mut out_params = encoder.output_params().clone();
    out_params.media_type = MediaType::Video;
    Ok((packets, out_params, pts))
}

/// The blobs sent with a picture's frame: its own (after the strip
/// rules), and for a layer its [`LayerRecord`] — the picture's size,
/// offset, disposal and blending, which the strip rules never remove.
fn frame_blobs(img: &Image, group: &Group, opts: &SaveOptions) -> Vec<MetadataBlob> {
    let mut blobs = opts.frame_blobs(img);
    if group.layered {
        blobs.retain(|b| !b.is(&LayerRecord::kind()));
        // The canvas is the stream's size, stated once on the stream.
        blobs.push(LayerRecord::of(img).on_stream_canvas().to_blob());
    }
    blobs
}

/// Whether the preferred encoder of `codec_id` declares that it
/// writes the [`LayerRecord`] of its frames.
fn encoder_takes_layers(ctx: &RuntimeContext, codec_id: &CodecId, opts: &SaveOptions) -> bool {
    preferred_encoder(ctx, codec_id, opts).is_some_and(|i| i.caps.embeds_blob(&LayerRecord::kind()))
}

/// Whether a layered list saved as `format` (a container name, file
/// extension or codec-only format, resolved as [`encode`] resolves it)
/// goes out as layers — each frame its own rectangle with its
/// [`LayerRecord`] — rather than coalesced to full canvases: the
/// target's encoder lists [`LayerRecord::KIND`] among its
/// `CodecCapabilities::embedded_blob_kinds`. `false` when the format
/// does not resolve.
pub fn encodes_layers(ctx: &RuntimeContext, format: &str, opts: &SaveOptions) -> bool {
    resolve_format(ctx, format)
        .is_ok_and(|target| encoder_takes_layers(ctx, &codec_for(ctx, &target, opts), opts))
}

/// The shape-change policy's guard: every frame an encoder receives has
/// the shape its stream was opened with (the gateway never sends
/// `Frame::StreamParams` to an encoder — a picture of another layout
/// is converted to the stream's, one of another size goes to a stream
/// of its own). A picture that still differs is refused by type rather
/// than handed to the encoder under the wrong description.
fn same_shape(img: &Image, group: &Group, dst: PixelFormat, index: usize) -> Result<()> {
    if group.layered {
        // A layer has its own size, stated in its record; the layout
        // is still the stream's.
        if img.format() != dst {
            return Err(Error::unsupported(format!(
                "layer {index} is {:?} after conversion; its output stream was opened for \
                 {dst:?}",
                img.format()
            )));
        }
        return Ok(());
    }
    let got = (img.width(), img.height(), img.format());
    if got != (group.width, group.height, dst) {
        return Err(Error::unsupported(format!(
            "picture {index} is {}x{} {:?} after conversion; its output stream was opened \
             for {}x{} {dst:?} and an encoder stream does not change shape mid-stream",
            got.0, got.1, got.2, group.width, group.height
        )));
    }
    Ok(())
}

/// An in-memory sink the muxer can own while we keep a handle to read
/// the finished bytes back.
#[derive(Clone, Default)]
struct SharedCursor(Arc<Mutex<Cursor<Vec<u8>>>>);

impl SharedCursor {
    fn into_bytes(self) -> Vec<u8> {
        match Arc::try_unwrap(self.0) {
            Ok(m) => m
                .into_inner()
                .unwrap_or_else(|p| p.into_inner())
                .into_inner(),
            Err(shared) => shared
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get_ref()
                .clone(),
        }
    }
}

impl Write for SharedCursor {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).flush()
    }
}

impl Seek for SharedCursor {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).seek(pos)
    }
}

/// Collect what an encoder has ready between two frames. Errors here
/// are not fatal: some image encoders answer `receive_packet` before
/// `flush` with an error other than `NeedMore` (they queue nothing
/// until the end), and anything real surfaces again after `flush`.
fn drain_packets_between_frames(enc: &mut dyn oxideav_core::Encoder, out: &mut Vec<Packet>) {
    while let Ok(p) = enc.receive_packet() {
        out.push(p);
    }
}

/// Collect everything a flushed encoder has. `NeedMore` / `Eof` end
/// the stream; any other error ends it too once the encode has
/// delivered at least one packet (an encoder that errors instead of
/// saying `Eof` after its last packet has still produced its output),
/// and is fatal when nothing came out at all.
fn drain_packets(enc: &mut dyn oxideav_core::Encoder, out: &mut Vec<Packet>) -> Result<()> {
    loop {
        match enc.receive_packet() {
            Ok(p) => out.push(p),
            Err(oxideav_core::Error::NeedMore) | Err(oxideav_core::Error::Eof) => return Ok(()),
            Err(_) if !out.is_empty() => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
}
