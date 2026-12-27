//! Layer sequences through the registry, against a mock animated
//! format registered the way a format crate registers ("OXLY": a
//! container and two codecs). The mock stores what the animated image
//! formats store — a canvas, a loop count, a background colour, and per
//! frame a rectangle, a delay, a disposal and a blending — and speaks
//! to the gateway only through the framework: stream parameters,
//! `Demuxer::metadata` / `Muxer::set_metadata`, packet durations, the
//! decoder option `layers` and the per-frame `image-layer` record.
//!
//! Like the format crates, its decoder composites by default — every
//! frame comes out as the canvas as displayed, without a record — and
//! hands out the stored rectangles, each with its record, when created
//! with `layers=true` (declared in its decoder option schema). A
//! second registration ([`ctx_without_the_option`]) is the same format
//! from a crate that offers no such option.
//!
//! The same files are also registered under the names `gif` and `png`
//! ([`named_ctx`]) for the two rules the gateway keys on a container:
//! a GIF's loop field, which counts repeats in the file and which
//! `oxideav-gif` reported raw before it reported plays, and PNG's
//! `bKGD`, which is not what an APNG canvas is cleared to.
//!
//! File layout (little-endian): `"OXLY" | canvas width u32 | height u32
//! | loop count u32 (`u32::MAX` = none) | background present u8 |
//! background RGBA 4 × u16 | frame count u32`, then per frame `delay ms
//! u32 | payload length u32 | payload`; a payload is the 28-byte layer
//! record followed by the picture's `Rgba` bytes.

use std::io::{Read, Seek, SeekFrom, Write};
use std::time::Duration;

use oxideav_core::{
    CodecCapabilities, CodecId, CodecInfo, CodecOptionsStruct, CodecParameters, CodecResolver,
    Decoder, Demuxer, Encoder, Error as CoreError, Frame, MAX_PROBE_SCORE, MediaType, Muxer,
    OptionField, OptionKind, OptionValue, Packet, PixelFormat, ProbeData, ProbeScore, ReadSeek,
    Result as CoreResult, RuntimeContext, StreamInfo, TimeBase, VideoFrame, VideoPlane, WriteSeek,
    parse_options,
};

use crate::layers::{self, LayerOptions, LayerSequence, OptimizeOptions};
use crate::{
    BACKGROUND_COLOR_KEY, Blend, Dispose, Image, ImageFile, LayerRecord, OpenOptions, Page,
    SaveOptions, decode_vec, decode_vec_with, encode_detailed, encode_frames, encodes_layers,
    format_background, opens_layers, parse_background,
};

const MAGIC: &[u8; 4] = b"OXLY";
const CONTAINER: &str = "oxly";
/// Writes layers: declares the record among its embedded blob kinds.
const CODEC: &str = "oxly";
/// The same coder without the declaration: it is handed full canvases.
const CODEC_FLAT: &str = "oxly_flat";
const MILLIS: TimeBase = TimeBase::new(1, 1000);

fn bad(what: &str) -> CoreError {
    CoreError::invalid(format!("oxly: {what}"))
}

/// The decoder options of the mock, as the format crates declare
/// theirs: `layers`, a boolean, off by default.
#[derive(Default)]
struct OxlyDecOpts {
    layers: bool,
}

impl CodecOptionsStruct for OxlyDecOpts {
    const SCHEMA: &'static [OptionField] = &[OptionField {
        name: "layers",
        kind: OptionKind::Bool,
        default: OptionValue::Bool(false),
        help: "hand out the stored rectangles with their layer record instead of canvases",
    }];

    fn apply(&mut self, key: &str, value: &OptionValue) -> CoreResult<()> {
        if key == "layers" {
            self.layers = value.as_bool()?;
        }
        Ok(())
    }
}

struct OxlyDecoder {
    id: CodecId,
    /// The stream's canvas.
    canvas: (u32, u32),
    /// The file's background colour (the stream's `extradata`).
    background: [u16; 4],
    /// Hand out the stored rectangles instead of compositing.
    layers: bool,
    /// The layers so far, for the compositor.
    seen: Vec<Image>,
    ready: Vec<VideoFrame>,
}

impl Decoder for OxlyDecoder {
    fn codec_id(&self) -> &CodecId {
        &self.id
    }

    fn send_packet(&mut self, packet: &Packet) -> CoreResult<()> {
        let (record, pixels) = packet
            .data
            .split_at_checked(LayerRecord::WIRE_LEN)
            .ok_or_else(|| bad("short payload"))?;
        let layer = LayerRecord::from_bytes(record).ok_or_else(|| bad("layer record"))?;
        if pixels.len() != layer.width as usize * layer.height as usize * 4 {
            return Err(bad("pixel count"));
        }
        if self.layers {
            // The rectangle as stored, saying where it goes.
            let frame = VideoFrame {
                pts: packet.pts,
                planes: vec![VideoPlane {
                    stride: layer.width as usize * 4,
                    data: pixels.to_vec(),
                }],
            };
            self.ready.push(frame.with_blob(layer.to_blob()));
            return Ok(());
        }
        // The canvas as displayed: no record, the stream's size. (The
        // mock replays its layers with the gateway's own compositor; a
        // format crate has its own.)
        let (cw, ch) = self.canvas;
        let shown = Image::from_rgba8(layer.width, layer.height, pixels.to_vec())
            .map_err(|_| bad("picture"))?
            .with_page(Page::new(cw, ch).with_offset(layer.page.x, layer.page.y))
            .with_dispose(layer.dispose)
            .with_blend(layer.blend);
        self.seen.push(shown);
        let opts = LayerOptions::new().with_background_rgba16(self.background);
        let canvases = layers::coalesce_with(&self.seen, &opts).map_err(|_| bad("composite"))?;
        let last = canvases.last().ok_or_else(|| bad("composite"))?;
        self.ready.push(VideoFrame {
            pts: packet.pts,
            planes: vec![VideoPlane {
                stride: cw as usize * 4,
                data: last.to_rgba8().map_err(|_| bad("composite"))?,
            }],
        });
        Ok(())
    }

    fn receive_frame(&mut self) -> CoreResult<Frame> {
        if self.ready.is_empty() {
            return Err(CoreError::NeedMore);
        }
        Ok(Frame::Video(self.ready.remove(0)))
    }

    fn flush(&mut self) -> CoreResult<()> {
        Ok(())
    }

    fn reset(&mut self) -> CoreResult<()> {
        self.ready.clear();
        self.seen.clear();
        Ok(())
    }
}

fn decoder_for(params: &CodecParameters, layers: bool) -> Box<dyn Decoder> {
    let mut background = [0u16; 4];
    for (c, b) in background
        .iter_mut()
        .zip(params.extradata.as_chunks::<2>().0)
    {
        *c = u16::from_le_bytes(*b);
    }
    Box::new(OxlyDecoder {
        id: params.codec_id.clone(),
        canvas: (params.width.unwrap_or(0), params.height.unwrap_or(0)),
        background,
        layers,
        seen: Vec::new(),
        ready: Vec::new(),
    })
}

/// The decoder with the `layers` option (unknown options are refused,
/// as `parse_options` does for every format crate).
fn make_decoder(params: &CodecParameters) -> CoreResult<Box<dyn Decoder>> {
    let opts: OxlyDecOpts = parse_options(&params.options)?;
    Ok(decoder_for(params, opts.layers))
}

/// The decoder of a crate that has no `layers` option: it declares no
/// schema, refuses the option and always composites.
fn make_decoder_without_the_option(params: &CodecParameters) -> CoreResult<Box<dyn Decoder>> {
    if params.options.get("layers").is_some() {
        return Err(CoreError::invalid("oxly: unknown option 'layers'"));
    }
    Ok(decoder_for(params, false))
}

struct OxlyEncoder {
    out: CodecParameters,
    pending: Vec<Packet>,
    done: bool,
}

impl Encoder for OxlyEncoder {
    fn codec_id(&self) -> &CodecId {
        &self.out.codec_id
    }

    fn output_params(&self) -> &CodecParameters {
        &self.out
    }

    fn send_frame(&mut self, frame: &Frame) -> CoreResult<()> {
        let Frame::Video(vf) = frame else {
            return Err(bad("video only"));
        };
        let (cw, ch) = (self.out.width.unwrap_or(0), self.out.height.unwrap_or(0));
        // Without a record the frame is the canvas itself.
        let layer = match vf.blob(&LayerRecord::kind()) {
            Some(blob) => LayerRecord::from_bytes(&blob.data).ok_or_else(|| bad("layer record"))?,
            None => LayerRecord::new(Page::new(cw, ch), cw, ch).with_blend(Blend::Source),
        };
        // What a real format's writer checks: the rectangle lies on
        // the canvas.
        let (x, y) = (i64::from(layer.page.x), i64::from(layer.page.y));
        if x < 0
            || y < 0
            || x + i64::from(layer.width) > i64::from(cw)
            || y + i64::from(layer.height) > i64::from(ch)
        {
            return Err(bad("frame outside the canvas"));
        }
        let plane = vf.image_planes().first().ok_or_else(|| bad("no plane"))?;
        let row = layer.width as usize * 4;
        let mut data = layer.to_bytes().to_vec();
        for r in 0..layer.height as usize {
            let at = r * plane.stride;
            data.extend_from_slice(
                plane
                    .data
                    .get(at..at + row)
                    .ok_or_else(|| bad("short plane"))?,
            );
        }
        let mut pkt = Packet::new(0, MILLIS, data);
        pkt.pts = vf.pts;
        pkt.flags.keyframe = true;
        self.pending.push(pkt);
        Ok(())
    }

    fn receive_packet(&mut self) -> CoreResult<Packet> {
        if !self.pending.is_empty() {
            return Ok(self.pending.remove(0));
        }
        Err(if self.done {
            CoreError::Eof
        } else {
            CoreError::NeedMore
        })
    }

    fn flush(&mut self) -> CoreResult<()> {
        self.done = true;
        Ok(())
    }
}

fn make_encoder(params: &CodecParameters) -> CoreResult<Box<dyn Encoder>> {
    if params.pixel_format != Some(PixelFormat::Rgba) {
        return Err(CoreError::unsupported("oxly encoder: Rgba only"));
    }
    let mut out = params.clone();
    out.media_type = MediaType::Video;
    Ok(Box::new(OxlyEncoder {
        out,
        pending: Vec::new(),
        done: false,
    }))
}

struct OxlyDemuxer {
    streams: Vec<StreamInfo>,
    metadata: Vec<(String, String)>,
    frames: std::collections::VecDeque<(u32, Vec<u8>)>,
    pts: i64,
}

/// How a registration of the mock states its loop count.
#[derive(Clone, Copy, PartialEq)]
enum Loops {
    /// The file's field is the number of plays and is reported as it
    /// is (APNG, WebP, JPEG XL).
    Plays,
    /// The file's field counts the repeats after the first pass (GIF);
    /// the demuxer reports plays — `n + 1`, `0` stays forever.
    RepeatsReportedAsPlays,
    /// The same file, reported raw: `oxideav-gif` up to 0.0.17.
    RepeatsReportedRaw,
}

fn open_demuxer_as(
    mut input: Box<dyn ReadSeek>,
    codec: &str,
    loops: Loops,
) -> CoreResult<Box<dyn Demuxer>> {
    input.seek(SeekFrom::Start(0))?;
    let mut buf = Vec::new();
    input.read_to_end(&mut buf)?;
    let word = |at: usize| -> CoreResult<u32> {
        let b = buf.get(at..at + 4).ok_or_else(|| bad("truncated"))?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if buf.get(..4) != Some(MAGIC.as_slice()) {
        return Err(bad("magic"));
    }
    let (w, h, field) = (word(4)?, word(8)?, word(12)?);
    let has_background = *buf.get(16).ok_or_else(|| bad("truncated"))? != 0;
    let colour = buf.get(17..25).ok_or_else(|| bad("truncated"))?;
    let count = word(25)?;
    let mut metadata = Vec::new();
    if field != u32::MAX {
        let stated = match loops {
            Loops::RepeatsReportedAsPlays if field > 0 => field + 1,
            _ => field,
        };
        metadata.push(("loop_count".to_string(), stated.to_string()));
    }
    if has_background {
        let c: Vec<u16> = colour
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect();
        metadata.push((
            BACKGROUND_COLOR_KEY.to_string(),
            format_background([c[0], c[1], c[2], c[3]]),
        ));
    }
    let mut frames = std::collections::VecDeque::new();
    let mut at = 29;
    let mut total = 0i64;
    for _ in 0..count {
        let (delay, len) = (word(at)?, word(at + 4)? as usize);
        let payload = buf
            .get(at + 8..at + 8 + len)
            .ok_or_else(|| bad("truncated"))?;
        frames.push_back((delay, payload.to_vec()));
        total += i64::from(delay);
        at += 8 + len;
    }
    let mut params = CodecParameters::video(CodecId::new(codec));
    params.width = Some(w);
    params.height = Some(h);
    params.pixel_format = Some(PixelFormat::Rgba);
    // What the compositing decoder clears to: this mock, like a GIF,
    // uses its background colour (transparent black without one).
    if has_background && codec != "png" {
        params.extradata = colour.to_vec();
    }
    Ok(Box::new(OxlyDemuxer {
        streams: vec![StreamInfo {
            index: 0,
            time_base: MILLIS,
            duration: Some(total),
            start_time: Some(0),
            params,
        }],
        metadata,
        frames,
        pts: 0,
    }))
}

fn open_demuxer(
    input: Box<dyn ReadSeek>,
    _codecs: &dyn CodecResolver,
) -> CoreResult<Box<dyn Demuxer>> {
    open_demuxer_as(input, CODEC, Loops::Plays)
}

fn open_demuxer_png(
    input: Box<dyn ReadSeek>,
    _codecs: &dyn CodecResolver,
) -> CoreResult<Box<dyn Demuxer>> {
    open_demuxer_as(input, "png", Loops::Plays)
}

fn open_demuxer_gif(
    input: Box<dyn ReadSeek>,
    _codecs: &dyn CodecResolver,
) -> CoreResult<Box<dyn Demuxer>> {
    open_demuxer_as(input, "gif", Loops::RepeatsReportedAsPlays)
}

fn open_demuxer_gif_raw(
    input: Box<dyn ReadSeek>,
    _codecs: &dyn CodecResolver,
) -> CoreResult<Box<dyn Demuxer>> {
    open_demuxer_as(input, "gif", Loops::RepeatsReportedRaw)
}

impl Demuxer for OxlyDemuxer {
    fn format_name(&self) -> &str {
        CONTAINER
    }

    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn metadata(&self) -> &[(String, String)] {
        &self.metadata
    }

    fn next_packet(&mut self) -> CoreResult<Packet> {
        let (delay, payload) = self.frames.pop_front().ok_or(CoreError::Eof)?;
        let mut pkt = Packet::new(0, MILLIS, payload);
        pkt.pts = Some(self.pts);
        pkt.dts = Some(self.pts);
        pkt.duration = Some(i64::from(delay));
        pkt.flags.keyframe = true;
        self.pts += i64::from(delay);
        Ok(pkt)
    }
}

struct OxlyMuxer {
    output: Box<dyn WriteSeek>,
    stream: StreamInfo,
    background: Option<[u16; 4]>,
    packets: Vec<Packet>,
}

fn open_muxer(output: Box<dyn WriteSeek>, streams: &[StreamInfo]) -> CoreResult<Box<dyn Muxer>> {
    let [stream] = streams else {
        return Err(bad("exactly one stream"));
    };
    Ok(Box::new(OxlyMuxer {
        output,
        stream: stream.clone(),
        background: None,
        packets: Vec::new(),
    }))
}

impl Muxer for OxlyMuxer {
    fn format_name(&self) -> &str {
        CONTAINER
    }

    fn write_header(&mut self) -> CoreResult<()> {
        Ok(())
    }

    fn write_packet(&mut self, packet: &Packet) -> CoreResult<()> {
        self.packets.push(packet.clone());
        Ok(())
    }

    fn set_metadata(&mut self, metadata: &[(String, String)]) -> CoreResult<()> {
        self.background = None;
        for (key, value) in metadata {
            if key == BACKGROUND_COLOR_KEY {
                self.background = Some(parse_background(value).ok_or_else(|| bad("background"))?);
            }
        }
        Ok(())
    }

    fn carries_metadata_key(&self, key: &str) -> bool {
        key == BACKGROUND_COLOR_KEY
    }

    fn write_trailer(&mut self) -> CoreResult<()> {
        let p = &self.stream.params;
        // The stream's `loop_count` option, in the file's unit; a
        // GIF's `-1` asks for no loop field.
        let plays = match p.options.get("loop_count") {
            Some("-1") if p.codec_id.as_str() == "gif" => u32::MAX,
            Some(v) => v.parse::<u32>().map_err(|_| bad("loop count"))?,
            None => u32::MAX,
        };
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&p.width.unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&p.height.unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&plays.to_le_bytes());
        out.push(u8::from(self.background.is_some()));
        for c in self.background.unwrap_or_default() {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&(self.packets.len() as u32).to_le_bytes());
        for pkt in &self.packets {
            let delay = pkt.duration.unwrap_or(0) as u32;
            out.extend_from_slice(&delay.to_le_bytes());
            out.extend_from_slice(&(pkt.data.len() as u32).to_le_bytes());
            out.extend_from_slice(&pkt.data);
        }
        self.output.write_all(&out)?;
        Ok(())
    }
}

fn probe(data: &ProbeData) -> ProbeScore {
    if data.buf.len() >= 4 && &data.buf[..4] == MAGIC {
        MAX_PROBE_SCORE
    } else {
        0
    }
}

fn caps(name: &str) -> CodecCapabilities {
    CodecCapabilities::video(name)
        .with_intra_only(true)
        .with_lossless(true)
        .with_pixel_formats(vec![PixelFormat::Rgba])
}

/// The mock's codec the way a format crate with layer support
/// registers it: the encoder lists the record, the decoder declares
/// the `layers` option.
fn layer_codec(id: &str) -> CodecInfo {
    CodecInfo::new(CodecId::new(id))
        .capabilities(caps("oxly_sw").with_embedded_blob_kind(LayerRecord::kind()))
        .decoder(make_decoder)
        .encoder(make_encoder)
        .decoder_options::<OxlyDecOpts>()
}

/// The same codec from a crate without layer support.
fn flat_codec(id: &str) -> CodecInfo {
    CodecInfo::new(CodecId::new(id))
        .capabilities(caps("oxly_flat_sw"))
        .decoder(make_decoder_without_the_option)
        .encoder(make_encoder)
}

fn containers(ctx: &mut RuntimeContext) {
    ctx.containers.register_demuxer(CONTAINER, open_demuxer);
    ctx.containers.register_muxer(CONTAINER, open_muxer);
    ctx.containers.register_extension("oxly", CONTAINER);
    ctx.containers.register_probe(CONTAINER, probe);
}

fn ctx() -> RuntimeContext {
    let mut ctx = RuntimeContext::new();
    ctx.codecs.register(layer_codec(CODEC));
    ctx.codecs.register(flat_codec(CODEC_FLAT));
    containers(&mut ctx);
    ctx
}

/// The format as a crate without the `layers` option registers it:
/// the decoder always composites, the encoder takes full canvases.
fn ctx_without_the_option() -> RuntimeContext {
    let mut ctx = RuntimeContext::new();
    ctx.codecs.register(flat_codec(CODEC));
    containers(&mut ctx);
    ctx
}

/// The mock registered as container and codec `name` (`gif` or `png`),
/// with or without layer support; a `gif` without it also reports its
/// loop field raw, as `oxideav-gif` did up to 0.0.17.
fn named_ctx(name: &'static str, layer_support: bool) -> RuntimeContext {
    let mut ctx = RuntimeContext::new();
    ctx.codecs.register(if layer_support {
        layer_codec(name)
    } else {
        flat_codec(name)
    });
    let demuxer = match (name, layer_support) {
        ("gif", true) => open_demuxer_gif,
        ("gif", false) => open_demuxer_gif_raw,
        _ => open_demuxer_png,
    };
    ctx.containers.register_demuxer(name, demuxer);
    ctx.containers.register_muxer(name, open_muxer);
    ctx.containers.register_extension(name, name);
    ctx.containers.register_probe(name, probe);
    ctx
}

/// Open as stored layers.
fn open_layers(ctx: &RuntimeContext, bytes: Vec<u8>) -> ImageFile {
    decode_vec_with(ctx, bytes, &OpenOptions::new().with_layers(true)).unwrap()
}

fn solid(w: u32, h: u32, c: [u8; 4]) -> Image {
    Image::from_rgba8(w, h, c.repeat((w * h) as usize)).unwrap()
}

/// A 12×9 animation using every disposal and both blends, with a frame
/// that runs off the canvas and one wholly outside it.
fn animation() -> Vec<Image> {
    let on = |img: Image, x, y| img.with_page(Page::new(12, 9).with_offset(x, y));
    vec![
        on(solid(12, 9, [200, 200, 200, 255]), 0, 0)
            .with_blend(Blend::Source)
            .with_dispose(Dispose::None)
            .with_delay_ticks(40, 1000),
        on(solid(4, 3, [255, 0, 0, 255]), 2, 1)
            .with_dispose(Dispose::Background)
            .with_delay_ticks(70, 1000),
        on(solid(5, 5, [0, 0, 255, 96]), 9, 6)
            .with_dispose(Dispose::Previous)
            .with_delay_ticks(0, 1000),
        on(solid(3, 3, [0, 255, 0, 128]), -1, -2)
            .with_blend(Blend::Source)
            .with_delay_ticks(30, 1000),
        on(solid(2, 2, [1, 2, 3, 255]), 40, 40)
            .with_dispose(Dispose::Background)
            .with_delay_ticks(55, 1000),
        on(solid(6, 2, [255, 255, 0, 255]), 3, 7).with_delay_ticks(20, 1000),
    ]
}

fn pictures(frames: &[Image]) -> Vec<(Page, u32, u32, Vec<u8>)> {
    frames
        .iter()
        .map(|f| (f.page(), f.width(), f.height(), f.to_rgba8().unwrap()))
        .collect()
}

/// The frames' sizes and pixels, whatever canvas each is declared on
/// (a composited picture is its own canvas).
fn pixels(frames: &[Image]) -> Vec<(u32, u32, Vec<u8>)> {
    frames
        .iter()
        .map(|f| (f.width(), f.height(), f.to_rgba8().unwrap()))
        .collect()
}

/// The frames show the same pictures: same geometry, and every pixel
/// identical or fully transparent in both.
fn assert_shows_same(a: &[Image], b: &[Image]) {
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert_eq!(
            (x.page(), x.width(), x.height()),
            (y.page(), y.width(), y.height())
        );
        let (px, py) = (x.to_rgba8().unwrap(), y.to_rgba8().unwrap());
        let pairs = px.as_chunks::<4>().0.iter().zip(py.as_chunks::<4>().0);
        for (k, (p, q)) in pairs.enumerate() {
            assert!(
                p == q || (p[3] == 0 && q[3] == 0),
                "frame {i} pixel {k}: {p:?} {q:?}"
            );
        }
    }
}

fn delays(frames: &[Image]) -> Vec<Option<Duration>> {
    frames.iter().map(Image::delay).collect()
}

#[test]
fn the_layer_record_round_trips_and_refuses_bad_bytes() {
    let record = LayerRecord::new(Page::new(640, 480).with_offset(-3, 70_000), 17, 9)
        .with_dispose(Dispose::Previous)
        .with_blend(Blend::Source);
    let bytes = record.to_bytes();
    assert_eq!(bytes.len(), LayerRecord::WIRE_LEN);
    assert_eq!(bytes[..4], [1, 3, 1, 0]);
    assert_eq!(bytes[4..8], 640u32.to_le_bytes());
    assert_eq!(bytes[12..16], (-3i32).to_le_bytes());
    assert_eq!(bytes[20..24], 17u32.to_le_bytes());
    assert_eq!(LayerRecord::from_bytes(&bytes), Some(record));
    let blob = record.to_blob();
    assert_eq!(blob.kind, LayerRecord::kind());
    assert_eq!(blob.kind.as_str(), "image-layer");
    assert!(blob.kind.follows_naming_rule());
    for (at, value) in [(0, 2), (1, 4), (2, 2), (3, 1)] {
        let mut b = bytes;
        b[at] = value;
        assert_eq!(LayerRecord::from_bytes(&b), None, "byte {at}");
    }
    let mut zero = bytes;
    zero[20..24].fill(0);
    assert_eq!(LayerRecord::from_bytes(&zero), None);
    assert_eq!(LayerRecord::from_bytes(&bytes[..27]), None);
    for dispose in [
        Dispose::Unspecified,
        Dispose::None,
        Dispose::Background,
        Dispose::Previous,
    ] {
        for blend in [Blend::Over, Blend::Source] {
            let r = record.with_dispose(dispose).with_blend(blend);
            assert_eq!(LayerRecord::from_bytes(&r.to_bytes()), Some(r));
        }
    }
    let img = solid(3, 2, [0; 4])
        .with_offset(5, 6)
        .with_dispose(Dispose::Background);
    let of = LayerRecord::of(&img);
    assert_eq!(
        (of.page, of.width, of.height),
        (Page::new(3, 2).with_offset(5, 6), 3, 2)
    );
    assert_eq!((of.dispose, of.blend), (Dispose::Background, Blend::Over));
}

#[test]
fn a_layered_list_is_written_as_layers_and_read_back_as_layers() {
    let ctx = ctx();
    let frames = animation();
    assert!(encodes_layers(&ctx, "oxly", &SaveOptions::new()));
    let done = encode_detailed(
        &ctx,
        &frames,
        "oxly",
        &SaveOptions::new().with_loop_count(3),
    )
    .unwrap();
    assert!(done.layered());
    let file = open_layers(&ctx, done.into_bytes());
    assert_eq!((file.len(), file.loop_count()), (frames.len(), Some(3)));
    let back = file.frames();
    // Geometry: the frames inside the canvas come back as they went;
    // the one running off it is cut to the canvas and the one outside
    // is a single transparent pixel.
    let want = layers::clip_to_canvas(&frames).unwrap();
    assert_eq!(pictures(back), pictures(&want));
    assert_eq!(back[3].page(), Page::new(12, 9));
    assert_eq!((back[3].width(), back[3].height()), (2, 1));
    assert_eq!(
        (back[4].width(), back[4].to_rgba8().unwrap()),
        (1, vec![0, 0, 0, 0])
    );
    for (b, w) in back.iter().zip(&want) {
        assert_eq!((b.dispose(), b.blend()), (w.dispose(), w.blend()));
        // The record became the picture's layer fields; it is not left
        // behind as a blob.
        assert!(b.frame_blobs().is_empty());
    }
    assert_eq!(back[1].dispose(), Dispose::Background);
    assert_eq!(back[2].dispose(), Dispose::Previous);
    assert_eq!(back[3].blend(), Blend::Source);
    assert_eq!(delays(back), delays(&frames));
    // And it plays the same.
    assert_eq!(
        pictures(&layers::coalesce(back).unwrap()),
        pictures(&layers::coalesce(&frames).unwrap())
    );
    // Written again, the file is byte for byte the same.
    let again = encode_frames(&ctx, back, "oxly", &SaveOptions::new()).unwrap();
    let first = encode_frames(
        &ctx,
        &frames,
        "oxly",
        &SaveOptions::new().with_loop_count(3),
    )
    .unwrap();
    assert_eq!(again, first);
}

#[test]
fn an_encoder_without_the_record_gets_full_canvases() {
    let ctx = ctx();
    let frames = animation();
    let flat = SaveOptions::new().with_codec(CODEC_FLAT);
    assert!(!encodes_layers(&ctx, "oxly", &flat));
    assert!(!encodes_layers(
        &ctx,
        "nothing-registered",
        &SaveOptions::new()
    ));
    let done = encode_detailed(&ctx, &frames, "oxly", &flat).unwrap();
    assert!(!done.layered());
    let file = decode_vec(&ctx, done.into_bytes()).unwrap();
    assert!(file.frames().iter().all(Image::is_full_canvas));
    assert_eq!(
        pixels(file.frames()),
        pixels(&layers::coalesce(&frames).unwrap())
    );
    // A list on two canvases cannot be one layered stream either.
    let mut two = frames.clone();
    two.push(solid(5, 5, [9, 9, 9, 255]).with_delay_ticks(10, 1000));
    assert!(encode_detailed(&ctx, &two, "oxly", &SaveOptions::new()).is_err());
    // A list that is not layered is written as it is.
    let plain = vec![solid(4, 4, [1, 1, 1, 255]), solid(4, 4, [2, 2, 2, 255])];
    assert!(
        !encode_detailed(&ctx, &plain, "oxly", &SaveOptions::new())
            .unwrap()
            .layered()
    );
}

#[test]
fn coalesce_optimise_write_keeps_the_rectangles_small() {
    let ctx = ctx();
    let seq = LayerSequence::new(animation())
        .unwrap()
        .with_loop_count(Some(0))
        .with_background_rgba8([0, 0, 64, 0]);
    let shown = seq.coalesce().unwrap();
    let small = shown
        .optimize(&OptimizeOptions::new().with_transparency(true))
        .unwrap();
    let bytes = small.encode(&ctx, "oxly", &SaveOptions::new()).unwrap();
    let file = open_layers(&ctx, bytes.clone());
    let back = LayerSequence::from_file(&file).unwrap();
    // The sequence fields survive: canvas, loop count, background.
    assert_eq!(back.canvas_size(), (12, 9));
    assert_eq!(back.loop_count(), Some(0));
    assert_eq!(back.background(), [0, 0, 64 * 257, 0]);
    assert_eq!(
        file.metadata()
            .iter()
            .filter(|(k, _)| k == BACKGROUND_COLOR_KEY)
            .count(),
        1
    );
    // The frames on disk are the optimiser's rectangles.
    assert_eq!(pictures(back.frames()), pictures(small.frames()));
    let area = |frames: &[Image]| -> u32 { frames.iter().map(|f| f.width() * f.height()).sum() };
    assert!(area(back.frames()) * 2 < area(shown.frames()));
    assert_eq!(
        bytes.len(),
        29 + back.len() * (8 + 28) + area(back.frames()) as usize * 4
    );
    // And the file plays as the original animation.
    assert_shows_same(back.coalesce().unwrap().frames(), shown.frames());
    // A coalesced list replays to itself: its frames replace the canvas.
    assert!(shown.frames().iter().all(|f| f.blend() == Blend::Source));
    assert_eq!(
        pictures(shown.coalesce().unwrap().frames()),
        pictures(shown.frames())
    );
    assert_eq!(delays(back.frames()), delays(seq.frames()));
    assert_eq!(back.total_delay(), seq.total_delay());
    // A caller-set background entry wins over the sequence's.
    let opts = SaveOptions::new().with_container_metadata_entry(BACKGROUND_COLOR_KEY, "#ffffffff");
    let file = decode_vec(&ctx, small.encode(&ctx, "oxly", &opts).unwrap()).unwrap();
    assert_eq!(
        LayerSequence::from_file(&file).unwrap().background(),
        [0xffff; 4]
    );
    // No loop count, transparent-black background: neither is written.
    let bare = LayerSequence::new(animation()).unwrap();
    let file = decode_vec(
        &ctx,
        bare.encode(&ctx, "oxly", &SaveOptions::new()).unwrap(),
    )
    .unwrap();
    assert_eq!((file.loop_count(), file.metadata().len()), (None, 0));
}

#[test]
fn a_malformed_record_and_the_pixel_budget() {
    let ctx = ctx();
    let frames = animation();
    let bytes = encode_frames(&ctx, &frames, "oxly", &SaveOptions::new()).unwrap();
    // Layers are budgeted at their own size: 108 + 12 + 9 + 2 + 1 + 12
    // pixels, not six canvases.
    let own: u64 = layers::clip_to_canvas(&frames)
        .unwrap()
        .iter()
        .map(|f| u64::from(f.width() * f.height()))
        .sum();
    assert_eq!(own, 144);
    let exact = OpenOptions::new().with_layers(true).with_max_pixels(own);
    assert_eq!(
        crate::decode_vec_with(&ctx, bytes.clone(), &exact)
            .unwrap()
            .len(),
        6
    );
    let tight = OpenOptions::new()
        .with_layers(true)
        .with_max_pixels(own - 1);
    assert!(matches!(
        crate::decode_vec_with(&ctx, bytes.clone(), &tight),
        Err(crate::Error::LimitExceeded(_))
    ));
    // Composited, the same file is six canvases.
    let canvases = OpenOptions::new().with_max_pixels(6 * 108);
    assert_eq!(
        decode_vec_with(&ctx, bytes.clone(), &canvases)
            .unwrap()
            .len(),
        6
    );
    assert!(matches!(
        decode_vec_with(&ctx, bytes.clone(), &canvases.with_max_pixels(6 * 108 - 1)),
        Err(crate::Error::LimitExceeded(_))
    ));
    // A decoder handing out a record the gateway cannot read is an
    // error, not a guess.
    struct Broken;
    impl Decoder for Broken {
        fn codec_id(&self) -> &CodecId {
            static ID: std::sync::OnceLock<CodecId> = std::sync::OnceLock::new();
            ID.get_or_init(|| CodecId::new(CODEC))
        }
        fn send_packet(&mut self, _: &Packet) -> CoreResult<()> {
            Ok(())
        }
        fn receive_frame(&mut self) -> CoreResult<Frame> {
            let frame = VideoFrame {
                pts: Some(0),
                planes: vec![VideoPlane {
                    stride: 48,
                    data: vec![0; 48 * 9],
                }],
            };
            let blob = oxideav_core::MetadataBlob::new(LayerRecord::kind(), vec![7u8; 5]);
            Ok(Frame::Video(frame.with_blob(blob)))
        }
        fn flush(&mut self) -> CoreResult<()> {
            Ok(())
        }
    }
    let mut ctx = RuntimeContext::new();
    ctx.codecs.register(
        CodecInfo::new(CodecId::new(CODEC))
            .capabilities(CodecCapabilities::video("oxly_broken"))
            .decoder(|_| Ok(Box::new(Broken))),
    );
    ctx.containers.register_demuxer(CONTAINER, open_demuxer);
    ctx.containers.register_probe(CONTAINER, probe);
    match decode_vec(&ctx, bytes) {
        Err(crate::Error::InvalidData(msg)) => assert!(msg.contains("image-layer"), "{msg}"),
        other => panic!("{:?}", other.map(|f| f.len())),
    }
}

/// Byte offsets of the 28-byte layer record of every frame of an OXLY
/// file.
fn record_offsets(file: &[u8]) -> Vec<usize> {
    let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let mut at = 29;
    (0..word(25))
        .map(|_| {
            let here = at + 8;
            at += 8 + word(at + 4);
            here
        })
        .collect()
}

#[test]
fn the_canvas_is_stated_on_the_stream_not_in_every_record() {
    let ctx = ctx();
    let frames = animation();
    let bytes = encode_frames(&ctx, &frames, "oxly", &SaveOptions::new()).unwrap();
    // The stream carries the canvas; every frame's record leaves it at
    // 0 × 0 ("the stream's") and states only what varies per layer.
    assert_eq!(bytes[4..12], [12, 0, 0, 0, 9, 0, 0, 0]);
    let records = record_offsets(&bytes);
    assert_eq!(records.len(), frames.len());
    let clipped = layers::clip_to_canvas(&frames).unwrap();
    for (&at, frame) in records.iter().zip(&clipped) {
        let r = LayerRecord::from_bytes(&bytes[at..at + LayerRecord::WIRE_LEN]).unwrap();
        assert_eq!((r.page.width, r.page.height), (0, 0));
        assert_eq!(r, LayerRecord::of(frame).on_stream_canvas());
        assert_eq!(LayerRecord::of(frame).page.width, 12);
    }
    let file = open_layers(&ctx, bytes.clone());
    assert!(
        file.iter()
            .all(|f| f.page().width == 12 && f.page().height == 9)
    );
    // A decoder that does repeat the canvas in its records is read the
    // same way.
    let mut stated = bytes.clone();
    for &at in &records {
        stated[at + 4..at + 12].copy_from_slice(&[12, 0, 0, 0, 9, 0, 0, 0]);
    }
    let same = open_layers(&ctx, stated);
    assert_eq!(pictures(same.frames()), pictures(file.frames()));
}

#[test]
fn an_opened_file_states_its_canvas_background_and_loop_count_once() {
    let ctx = ctx();
    let seq = LayerSequence::new(animation())
        .unwrap()
        .with_loop_count(Some(4))
        .with_background_rgba8([10, 20, 30, 255]);
    let done = seq
        .encode_detailed(&ctx, "oxly", &SaveOptions::new())
        .unwrap();
    assert!(done.layered());
    let file = open_layers(&ctx, done.into_bytes());
    assert_eq!(file.canvas_size(), (12, 9));
    assert_eq!(file.loop_count(), Some(4));
    assert_eq!(
        file.background(),
        Some([10 * 257, 20 * 257, 30 * 257, 0xffff])
    );
    let back = file.layers().unwrap();
    assert_eq!(
        (back.canvas_size(), back.loop_count(), back.background()),
        (seq.canvas_size(), seq.loop_count(), seq.background())
    );
    assert_shows_same(
        back.coalesce().unwrap().frames(),
        seq.coalesce().unwrap().frames(),
    );
    // A file that states no background.
    let bare = decode_vec(
        &ctx,
        encode_frames(&ctx, &animation(), "oxly", &SaveOptions::new()).unwrap(),
    )
    .unwrap();
    assert_eq!(bare.background(), None);
    // A one-picture file is its own canvas.
    let one = decode_vec(
        &ctx,
        encode_frames(
            &ctx,
            &[solid(7, 5, [1, 2, 3, 255])],
            "oxly",
            &SaveOptions::new(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!((one.len(), one.canvas_size()), (1, (7, 5)));
    assert_eq!(one.layers().unwrap().len(), 1);
}

#[test]
fn a_sequence_saves_to_a_path_and_opens_as_the_same_layers() {
    let ctx = ctx();
    let seq = LayerSequence::new(animation())
        .unwrap()
        .with_loop_count(Some(2));
    let dir = std::env::temp_dir().join(format!("oxideav-image-seq-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("anim.oxly");
    let done = seq.save(&ctx, &path, &SaveOptions::new()).unwrap();
    assert!(done.layered());
    let file = crate::open_with(&ctx, &path, &OpenOptions::new().with_layers(true)).unwrap();
    let opened = LayerSequence::open(&ctx, &path, &OpenOptions::new()).unwrap();
    let shown = crate::open(&ctx, &path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(file.loop_count(), Some(2));
    assert_eq!(
        pictures(file.frames()),
        pictures(seq.clip_to_canvas().unwrap().frames())
    );
    // `LayerSequence::open` is that open as a sequence.
    assert_eq!(pictures(opened.frames()), pictures(file.frames()));
    assert_eq!(opened.loop_count(), Some(2));
    // The plain open shows the animation: full canvases.
    assert_eq!(
        pixels(shown.frames()),
        pixels(seq.coalesce().unwrap().frames())
    );
}

#[test]
fn the_sequence_runs_every_list_operation_on_its_own_canvas_and_background() {
    let seq = LayerSequence::new(animation())
        .unwrap()
        .with_background_rgba8([9, 9, 9, 255]);
    let opts = seq.layer_options();
    let shown = seq.coalesce().unwrap();
    // Each method is the list operation with the sequence's background.
    for (name, got, want) in [
        (
            "optimize_frame",
            shown.optimize_frame().unwrap(),
            layers::optimize_frame(shown.frames()).unwrap(),
        ),
        (
            "optimize_plus",
            shown.optimize_plus().unwrap(),
            layers::optimize_plus(shown.frames()).unwrap(),
        ),
        (
            "optimize_transparency",
            seq.optimize_transparency().unwrap(),
            layers::optimize_transparency_with(seq.frames(), &opts).unwrap(),
        ),
        (
            "apply_disposal",
            seq.apply_disposal().unwrap(),
            layers::apply_disposal_with(seq.frames(), &opts).unwrap(),
        ),
        (
            "compare_clear",
            shown.compare_clear().unwrap(),
            layers::compare_clear(shown.frames()).unwrap(),
        ),
        (
            "compare_overlay",
            shown.compare_overlay().unwrap(),
            layers::compare_overlay(shown.frames()).unwrap(),
        ),
        (
            "remove_zero",
            seq.remove_zero(),
            layers::remove_zero(seq.frames()),
        ),
        (
            "clip_to_canvas",
            seq.clip_to_canvas().unwrap(),
            layers::clip_to_canvas(seq.frames()).unwrap(),
        ),
        (
            "translate",
            seq.translate(2, -1).unwrap(),
            layers::translate(seq.frames(), 2, -1).unwrap(),
        ),
        (
            "with_delay_ticks",
            seq.with_delay_ticks(7, 100),
            layers::set_delay_ticks(seq.frames(), 7, 100),
        ),
    ] {
        assert_eq!(pictures(got.frames()), pictures(&want), "{name}");
        assert_eq!(delays(got.frames()), delays(&want), "{name}");
        assert_eq!(
            (got.canvas_size(), got.background(), got.loop_count()),
            (seq.canvas_size(), seq.background(), seq.loop_count()),
            "{name}"
        );
    }
    assert_eq!(seq.remove_zero().len(), seq.len() - 1);
    // The optimised coalesced sequence plays as the animation; the
    // disposal applied leaves the background where a frame cleared.
    let opaque: Vec<Image> = animation()
        .iter()
        .map(|f| {
            let mut px = f.to_rgba8().unwrap();
            px.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
            Image::from_rgba8(f.width(), f.height(), px)
                .unwrap()
                .with_page(f.page())
                .with_dispose(f.dispose())
                .with_blend(f.blend())
        })
        .collect();
    let opaque = LayerSequence::new(opaque).unwrap().coalesce().unwrap();
    for small in [
        opaque.optimize_frame().unwrap(),
        opaque.optimize_plus().unwrap(),
        opaque
            .optimize_frame()
            .unwrap()
            .optimize_transparency()
            .unwrap(),
    ] {
        let area =
            |s: &LayerSequence| -> u32 { s.frames().iter().map(|f| f.width() * f.height()).sum() };
        assert!(area(&small) * 2 < area(&opaque));
        let replay = small.coalesce().unwrap();
        // optimize_plus may add clearing frames: compare what is shown
        // for a delay, which here is every frame of the input.
        if replay.len() == opaque.len() {
            assert_shows_same(replay.frames(), opaque.frames());
        }
    }
    let left = seq.apply_disposal().unwrap();
    assert_eq!(
        left.frames()[1].to_rgba8().unwrap()[(12 + 2) * 4..][..4],
        [9, 9, 9, 255]
    );
    // trim_bounds makes the frames' bounding box the canvas: from -1,-2
    // to 42,42.
    let tight = seq.trim_bounds();
    assert_eq!(tight.canvas_size(), (43, 44));
    assert_eq!(tight.frames()[3].page(), Page::new(43, 44));
    assert_eq!(tight.frames()[0].offset(), (1, 2));
    assert_eq!(
        pictures(tight.frames()),
        pictures(&layers::trim_bounds(seq.frames()))
    );
    // composite: a one-frame sequence is drawn onto every frame.
    let stamp = LayerSequence::new(vec![solid(1, 1, [255, 255, 255, 255])]).unwrap();
    let stamped = shown.composite(&stamp, 5, 4).unwrap();
    assert_eq!(stamped.len(), shown.len());
    for f in stamped.frames() {
        assert_eq!(f.page(), Page::new(12, 9));
        assert_eq!(
            f.to_rgba8().unwrap()[(4 * 12 + 5) * 4..][..4],
            [255, 255, 255, 255]
        );
    }
    assert_eq!(
        pictures(stamped.frames()),
        pictures(&layers::composite_layers(shown.frames(), stamp.frames(), 5, 4).unwrap())
    );
    // append: side by side on the background.
    let strip = shown.append(layers::Direction::Horizontal).unwrap();
    assert_eq!((strip.width(), strip.height()), (12 * 6, 9));
    let column = seq.append(layers::Direction::Vertical).unwrap();
    assert_eq!(
        (column.width(), column.height()),
        (12, 9 + 3 + 5 + 3 + 2 + 2)
    );
    // Below the 4-wide second frame the column shows the background.
    assert_eq!(
        column.to_rgba8().unwrap()[(9 * 12 + 11) * 4..][..4],
        [9, 9, 9, 255]
    );
}

/// What the layer fields of a list are, frame by frame.
fn fields(frames: &[Image]) -> Vec<(Page, Dispose, Blend)> {
    frames
        .iter()
        .map(|f| (f.page(), f.dispose(), f.blend()))
        .collect()
}

#[test]
fn a_plain_open_composites_and_a_layered_open_asks_for_the_layers_option() {
    let ctx = ctx();
    let seq = LayerSequence::new(animation())
        .unwrap()
        .with_loop_count(Some(2))
        .with_background_rgba8([40, 50, 60, 255]);
    let bytes = seq.encode(&ctx, "oxly", &SaveOptions::new()).unwrap();
    let shown = seq.coalesce().unwrap();

    // Default: the decoder is created without the option and hands out
    // the animation as displayed — full canvases that replace the
    // canvas, no record, nothing left among the blobs.
    let plain = decode_vec(&ctx, bytes.clone()).unwrap();
    assert_eq!(plain.len(), 6);
    assert_eq!(pixels(plain.frames()), pixels(shown.frames()));
    for f in &plain {
        assert!(f.is_full_canvas() && f.frame_blobs().is_empty());
        assert_eq!(
            (f.dispose(), f.blend()),
            (Dispose::Unspecified, Blend::Source)
        );
    }
    assert_eq!(delays(plain.frames()), delays(seq.frames()));

    // `layers`: the stored rectangles with their fields.
    assert!(opens_layers(&ctx, "oxly") && opens_layers(&ctx, ".OXLY"));
    let layered = open_layers(&ctx, bytes.clone());
    let stored = seq.clip_to_canvas().unwrap();
    assert_eq!(pictures(layered.frames()), pictures(stored.frames()));
    assert_eq!(fields(layered.frames()), fields(stored.frames()));
    assert_eq!(delays(layered.frames()), delays(seq.frames()));
    assert!(layered.iter().any(|f| !f.is_full_canvas()));
    // What the file states once is the same either way.
    for file in [&plain, &layered] {
        assert_eq!(
            (file.canvas_size(), file.loop_count(), file.background()),
            (
                (12, 9),
                Some(2),
                Some([40 * 257, 50 * 257, 60 * 257, 0xffff])
            )
        );
    }
    // Both opens play the same pictures.
    assert_eq!(
        pixels(layered.layers().unwrap().coalesce().unwrap().frames()),
        pixels(plain.frames())
    );
    assert_eq!(
        pixels(plain.layers().unwrap().coalesce().unwrap().frames()),
        pixels(plain.frames())
    );
    // `LayerSequence::decode` is the layered open as a sequence.
    let decoded = LayerSequence::decode(&ctx, bytes.clone(), &OpenOptions::new()).unwrap();
    assert_eq!(pictures(decoded.frames()), pictures(layered.frames()));
    assert_eq!(
        (
            decoded.canvas_size(),
            decoded.loop_count(),
            decoded.background()
        ),
        (seq.canvas_size(), seq.loop_count(), seq.background())
    );

    // Saved again: the layers go out as layers, byte for byte the file
    // they came from; the composited pictures as full canvases.
    let opts = SaveOptions::new();
    let again = encode_detailed(&ctx, layered.frames(), "oxly", &opts).unwrap();
    assert!(again.layered());
    assert_eq!(again.bytes(), bytes.as_slice());
    let flat = encode_detailed(&ctx, plain.frames(), "oxly", &opts).unwrap();
    assert!(!flat.layered());
    assert_eq!(flat.bytes().len(), 29 + 6 * (8 + 28 + 12 * 9 * 4));

    // The caller's own `layers` decoder option wins over the flag, and
    // works without it.
    let off = OpenOptions::new()
        .with_layers(true)
        .with_decoder_option("layers", "false");
    let file = decode_vec_with(&ctx, bytes.clone(), &off).unwrap();
    assert_eq!(pictures(file.frames()), pictures(plain.frames()));
    let on = OpenOptions::new().with_decoder_option("layers", "true");
    let file = decode_vec_with(&ctx, bytes.clone(), &on).unwrap();
    assert_eq!(pictures(file.frames()), pictures(layered.frames()));

    // One picture of a layered open is the first stored rectangle.
    let first = OpenOptions::new().with_layers(true).with_max_frames(1);
    let file = decode_vec_with(&ctx, bytes, &first).unwrap();
    assert_eq!(pictures(file.frames()), pictures(&stored.frames()[..1]));
}

#[test]
fn a_decoder_without_the_option_opens_composited_whatever_is_asked() {
    let ctx = ctx_without_the_option();
    let frames = animation();
    let bytes = encode_frames(&ctx, &frames, "oxly", &SaveOptions::new()).unwrap();
    assert!(!opens_layers(&ctx, "oxly"));
    assert!(!opens_layers(&ctx, "nothing-registered"));
    assert!(!encodes_layers(&ctx, "oxly", &SaveOptions::new()));
    let shown = layers::coalesce(&frames).unwrap();
    let plain = decode_vec(&ctx, bytes.clone()).unwrap();
    // Asking for layers is not an error: the option is not sent to a
    // decoder that does not declare it.
    let asked = open_layers(&ctx, bytes.clone());
    for file in [&plain, &asked] {
        assert_eq!(pixels(file.frames()), pixels(&shown));
        assert!(file.iter().all(Image::is_full_canvas));
    }
    // The sequence of such a file is its canvases and plays the same.
    let seq = LayerSequence::decode(&ctx, bytes.clone(), &OpenOptions::new()).unwrap();
    assert_eq!(pictures(seq.coalesce().unwrap().frames()), pictures(&shown));
    // Sent by name, the unknown option is the decoder's to refuse.
    let named = OpenOptions::new().with_decoder_option("layers", "true");
    assert!(decode_vec_with(&ctx, bytes, &named).is_err());
}

#[test]
fn the_loop_count_is_plays_with_a_gif_that_reports_plays_and_one_that_reports_repeats() {
    let frames = vec![
        solid(4, 4, [1, 1, 1, 255]).with_delay_ticks(5, 100),
        solid(4, 4, [2, 2, 2, 255]).with_delay_ticks(5, 100),
    ];
    // The loop field a GIF stores for `plays`, and what reading it
    // gives: one play has no field.
    let cases: [(u32, u32, Option<u32>); 5] = [
        (0, 0, Some(0)),
        (1, u32::MAX, None),
        (2, 1, Some(2)),
        (3, 2, Some(3)),
        (65_536, 65_535, Some(65_536)),
    ];
    for layer_support in [true, false] {
        let ctx = named_ctx("gif", layer_support);
        for (plays, field, read) in cases {
            let opts = SaveOptions::new().with_loop_count(plays);
            let bytes = encode_frames(&ctx, &frames, "gif", &opts).unwrap();
            assert_eq!(
                u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
                field,
                "{plays} plays, layer support {layer_support}"
            );
            let file = decode_vec(&ctx, bytes).unwrap();
            assert_eq!(file.container(), "gif");
            assert_eq!(
                file.loop_count(),
                read,
                "{plays} plays, layer support {layer_support}"
            );
            assert!(file.iter().all(|f| f.loop_count() == read));
            // The pair itself is the crate's: plays from the one that
            // has the `layers` option, the raw field from the other.
            let pair = file
                .metadata()
                .iter()
                .find(|(k, _)| k == "loop_count")
                .map(|(_, v)| v.as_str());
            let want = match (read, layer_support) {
                (None, _) => None,
                (Some(_), true) => read.map(|n| n.to_string()),
                (Some(_), false) => Some(field.to_string()),
            };
            assert_eq!(pair, want.as_deref());
            // Written again without a count of its own, the file keeps
            // its plays.
            let again = encode_frames(&ctx, file.frames(), "gif", &SaveOptions::new()).unwrap();
            assert_eq!(
                decode_vec(&ctx, again).unwrap().loop_count(),
                read,
                "{plays} plays, layer support {layer_support}"
            );
        }
    }
    // Every other container's pair is plays as it stands.
    let ctx = ctx();
    for plays in [0u32, 1, 2, 7] {
        let opts = SaveOptions::new().with_loop_count(plays);
        let bytes = encode_frames(&ctx, &frames, "oxly", &opts).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), plays);
        assert_eq!(decode_vec(&ctx, bytes).unwrap().loop_count(), Some(plays));
    }
}

#[test]
fn a_png_background_is_reported_but_is_not_the_canvas_an_animation_clears_to() {
    let green = [0, 0xffff, 0, 0xffff];
    let seq = LayerSequence::new(animation())
        .unwrap()
        .with_background_rgba16(green);
    for (name, fill) in [("png", None), ("gif", Some(green))] {
        let ctx = named_ctx(name, true);
        let bytes = seq.encode(&ctx, name, &SaveOptions::new()).unwrap();
        let file = open_layers(&ctx, bytes.clone());
        assert_eq!(file.container(), name);
        // The colour the file states is reported whatever the format.
        assert_eq!(file.background(), Some(green), "{name}");
        assert_eq!(file.canvas_background(), fill, "{name}");
        let back = file.layers().unwrap();
        assert_eq!(back.background(), fill.unwrap_or([0; 4]), "{name}");
        // Frame 1 clears its rectangle: to the background in a GIF, to
        // transparent black in an APNG. Pixel (2, 1) of what is shown
        // after it.
        let after = back.apply_disposal().unwrap();
        let px = after.frames()[1].to_rgba8().unwrap();
        let want = if fill.is_some() {
            [0, 255, 0, 255]
        } else {
            [0, 0, 0, 0]
        };
        assert_eq!(px[(12 + 2) * 4..][..4], want, "{name}");
        // The composited open agrees with the sequence.
        let plain = decode_vec(&ctx, bytes).unwrap();
        assert_eq!(
            pixels(plain.frames()),
            pixels(back.coalesce().unwrap().frames()),
            "{name}"
        );
        // Written again, the stated colour is still in the file.
        let again = back.encode(&ctx, name, &SaveOptions::new()).unwrap();
        assert_eq!(open_layers(&ctx, again).background(), Some(green), "{name}");
    }
}
