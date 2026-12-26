//! Implementation selection ([`crate::HardwarePolicy`]) against stub
//! decoders and encoders in private registries: the order candidates
//! are tried in, the restart on the next one, and the error when all
//! of them fail.
//!
//! Every test registers its own codec ids and stub tags, so the
//! counters below are not shared between tests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

use oxideav_core::{
    CodecCapabilities, CodecId, CodecInfo, CodecParameters, CodecResolver, Decoder, Demuxer,
    Encoder, Error, Frame, Packet, PixelFormat, ReadSeek, Result, RuntimeContext, StreamInfo,
    TimeBase, VideoFrame, VideoPlane,
};

use crate::{
    HardwarePolicy, Image, ImageError, ImageFile, OpenOptions, SaveOptions, decode_bytes_with,
    encode, resolve_target,
};

/// Packets (pictures) per stream.
const PICTURES: u8 = 3;

/// Per stub tag: instances built, and packets (frames) they were sent.
static BUILT: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];
static SENT: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];

fn built(tag: usize) -> usize {
    BUILT[tag].load(Ordering::SeqCst)
}

fn sent(tag: usize) -> usize {
    SENT[tag].load(Ordering::SeqCst)
}

// Stub behaviours.
/// The factory refuses.
const REFUSE: u8 = 0;
/// Works: one 1×1 `Gray8` picture per packet, its sample the stub's
/// tag (one packet holding the tag per frame, for an encoder).
const OK: u8 = 1;
/// Constructs, then refuses every packet (frame) as unsupported —
/// after having claimed a 2×2 `Rgba` output.
const FAIL_SEND: u8 = 2;
/// Takes the packet, then fails when asked for the picture.
const FAIL_RECEIVE: u8 = 3;
/// Constructs, then reports every packet (frame) as invalid data.
const BAD_DATA: u8 = 4;
/// Decodes the first packet, reports the second as invalid data.
const OK_THEN_FAIL: u8 = 5;
/// Takes every packet without output and fails at the flush.
const FAIL_FLUSH: u8 = 6;
/// Takes everything and produces nothing (encoder).
const NO_OUTPUT: u8 = 7;

fn message(kind: u8, tag: usize) -> String {
    format!("stub {tag} (behaviour {kind})")
}

struct StubDecoder {
    id: CodecId,
    kind: u8,
    tag: usize,
    pending: VecDeque<u8>,
    seen: usize,
    eof: bool,
}

impl Decoder for StubDecoder {
    fn codec_id(&self) -> &CodecId {
        &self.id
    }
    fn send_packet(&mut self, p: &Packet) -> Result<()> {
        SENT[self.tag].fetch_add(1, Ordering::SeqCst);
        // Every candidate is fed the stream from its start.
        assert_eq!(p.data, [self.seen as u8], "stub {} packet order", self.tag);
        self.seen += 1;
        match self.kind {
            FAIL_SEND => Err(Error::unsupported(message(self.kind, self.tag))),
            BAD_DATA => Err(Error::invalid(message(self.kind, self.tag))),
            OK_THEN_FAIL if self.seen > 1 => Err(Error::invalid(message(self.kind, self.tag))),
            FAIL_FLUSH => Ok(()),
            _ => {
                self.pending.push_back(p.data[0]);
                Ok(())
            }
        }
    }
    fn receive_frame(&mut self) -> Result<Frame> {
        let Some(n) = self.pending.pop_front() else {
            return Err(if self.eof {
                Error::Eof
            } else {
                Error::NeedMore
            });
        };
        if self.kind == FAIL_RECEIVE {
            return Err(Error::other(message(self.kind, self.tag)));
        }
        Ok(Frame::Video(VideoFrame {
            pts: Some(n as i64),
            planes: vec![VideoPlane {
                stride: 1,
                data: vec![self.tag as u8],
            }],
        }))
    }
    fn flush(&mut self) -> Result<()> {
        if self.kind == FAIL_FLUSH {
            return Err(Error::unsupported(message(self.kind, self.tag)));
        }
        self.eof = true;
        Ok(())
    }
    fn output_params(&self) -> Option<CodecParameters> {
        // The stubs that fail late describe an output the working ones
        // do not have: it must not outlive them.
        matches!(self.kind, FAIL_SEND | FAIL_RECEIVE | FAIL_FLUSH).then(|| {
            let mut p = CodecParameters::video(self.id.clone());
            p.width = Some(2);
            p.height = Some(2);
            p.pixel_format = Some(PixelFormat::Rgba);
            p
        })
    }
}

fn make_decoder<const KIND: u8, const TAG: usize>(
    params: &CodecParameters,
) -> Result<Box<dyn Decoder>> {
    if KIND == REFUSE {
        return Err(Error::unsupported(message(KIND, TAG)));
    }
    BUILT[TAG].fetch_add(1, Ordering::SeqCst);
    Ok(Box::new(StubDecoder {
        id: params.codec_id.clone(),
        kind: KIND,
        tag: TAG,
        pending: VecDeque::new(),
        seen: 0,
        eof: false,
    }))
}

struct StubEncoder {
    params: CodecParameters,
    kind: u8,
    tag: usize,
    pending: VecDeque<Packet>,
    eof: bool,
}

impl Encoder for StubEncoder {
    fn codec_id(&self) -> &CodecId {
        &self.params.codec_id
    }
    fn output_params(&self) -> &CodecParameters {
        &self.params
    }
    fn send_frame(&mut self, _: &Frame) -> Result<()> {
        SENT[self.tag].fetch_add(1, Ordering::SeqCst);
        match self.kind {
            FAIL_SEND => Err(Error::unsupported(message(self.kind, self.tag))),
            BAD_DATA => Err(Error::invalid(message(self.kind, self.tag))),
            NO_OUTPUT => Ok(()),
            _ => {
                self.pending
                    .push_back(Packet::new(0, TimeBase::MILLIS, vec![self.tag as u8]));
                Ok(())
            }
        }
    }
    fn receive_packet(&mut self) -> Result<Packet> {
        self.pending.pop_front().ok_or(if self.eof {
            Error::Eof
        } else {
            Error::NeedMore
        })
    }
    fn flush(&mut self) -> Result<()> {
        self.eof = true;
        Ok(())
    }
}

fn make_encoder<const KIND: u8, const TAG: usize>(
    params: &CodecParameters,
) -> Result<Box<dyn Encoder>> {
    if KIND == REFUSE {
        return Err(Error::unsupported(message(KIND, TAG)));
    }
    BUILT[TAG].fetch_add(1, Ordering::SeqCst);
    Ok(Box::new(StubEncoder {
        params: params.clone(),
        kind: KIND,
        tag: TAG,
        pending: VecDeque::new(),
        eof: false,
    }))
}

/// `STREAMS` 1×1 `Gray8` video streams, stream `i` of codec
/// `pick<C + i>`, each with `PICTURES` packets `[0]`, `[1]`, …,
/// interleaved in stream order.
struct Demux {
    streams: Vec<StreamInfo>,
    next: usize,
}

impl Demuxer for Demux {
    fn format_name(&self) -> &str {
        "pick"
    }
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn next_packet(&mut self) -> Result<Packet> {
        let n = self.streams.len();
        if self.next == n * PICTURES as usize {
            return Err(Error::Eof);
        }
        let (stream, picture) = (self.next % n, self.next / n);
        self.next += 1;
        Ok(
            Packet::new(stream as u32, TimeBase::new(1, 10), vec![picture as u8])
                .with_pts(picture as i64),
        )
    }
}

fn codec(c: usize) -> String {
    format!("pick{c}")
}

fn open_demuxer<const C: usize, const STREAMS: usize>(
    _: Box<dyn ReadSeek>,
    _: &dyn CodecResolver,
) -> Result<Box<dyn Demuxer>> {
    let streams = (0..STREAMS)
        .map(|i| {
            let mut params = CodecParameters::video(CodecId::new(codec(C + i)));
            params.width = Some(1);
            params.height = Some(1);
            params.pixel_format = Some(PixelFormat::Gray8);
            StreamInfo {
                index: i as u32,
                time_base: TimeBase::new(1, 10),
                duration: None,
                start_time: Some(0),
                params,
            }
        })
        .collect();
    Ok(Box::new(Demux { streams, next: 0 }))
}

/// A context whose container `pick<C>` has `STREAMS` streams.
fn container<const C: usize, const STREAMS: usize>() -> RuntimeContext {
    let mut ctx = RuntimeContext::new();
    let name = codec(C);
    ctx.containers
        .register_demuxer(&name, open_demuxer::<C, STREAMS>);
    ctx.containers.register_extension(&name, &name);
    ctx
}

fn caps(tag: usize, hardware: bool) -> CodecCapabilities {
    let caps = CodecCapabilities::video(format!("stub{tag}")).with_intra_only(true);
    if hardware {
        // What a hardware bridge registers: ahead of software by rank.
        caps.with_hardware(true).with_priority(10)
    } else {
        caps
    }
}

fn add_decoder<const KIND: u8, const TAG: usize>(
    ctx: &mut RuntimeContext,
    c: usize,
    caps: CodecCapabilities,
) {
    ctx.codecs.register(
        CodecInfo::new(CodecId::new(codec(c)))
            .capabilities(caps)
            .decoder(make_decoder::<KIND, TAG>),
    );
}

fn add_encoder<const KIND: u8, const TAG: usize>(
    ctx: &mut RuntimeContext,
    c: usize,
    caps: CodecCapabilities,
) {
    ctx.codecs.register(
        CodecInfo::new(CodecId::new(codec(c)))
            .capabilities(caps)
            .encoder(make_encoder::<KIND, TAG>),
    );
}

fn open(ctx: &RuntimeContext, c: usize, opts: OpenOptions) -> crate::Result<ImageFile> {
    decode_bytes_with(ctx, &[0u8; 4], &opts.with_ext_hint(codec(c)))
}

/// Every picture is a 1×1 `Gray8` sample holding the tag of the stub
/// that decoded it.
fn decoded_by(file: &ImageFile) -> Vec<u8> {
    file.iter()
        .map(|img| {
            assert_eq!(
                (img.width(), img.height(), img.format()),
                (1, 1, PixelFormat::Gray8)
            );
            img.frame().image_planes()[0].data[0]
        })
        .collect()
}

fn core_error<T: std::fmt::Debug>(r: crate::Result<T>) -> Error {
    match r {
        Err(ImageError::Core(e)) => e,
        other => panic!("expected a codec error, got {other:?}"),
    }
}

#[test]
fn a_decoder_refused_at_construction_gives_way_to_the_next() {
    let mut ctx = container::<10, 1>();
    add_decoder::<REFUSE, 10>(&mut ctx, 10, caps(10, false));
    add_decoder::<OK, 11>(&mut ctx, 10, caps(11, false));
    let file = open(&ctx, 10, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [11; 3]);
    assert_eq!((built(11), sent(11)), (1, 3));
}

#[test]
fn a_decoder_failing_on_its_first_packet_gives_way_to_the_next() {
    let mut ctx = container::<20, 1>();
    add_decoder::<FAIL_SEND, 20>(&mut ctx, 20, caps(20, false));
    add_decoder::<OK, 21>(&mut ctx, 20, caps(21, false));
    let file = open(&ctx, 20, OpenOptions::new()).unwrap();
    // The second one decoded every picture from the first packet on,
    // each once, and the first one's 2×2 Rgba claim is gone.
    assert_eq!(decoded_by(&file), [21; 3]);
    assert_eq!((built(20), sent(20)), (1, 1));
    assert_eq!((built(21), sent(21)), (1, 3));
    assert_eq!(
        file.primary().params().pixel_format,
        Some(PixelFormat::Gray8)
    );
    let delays: Vec<_> = file.iter().map(|i| i.timestamp()).collect();
    assert_eq!(delays.len(), 3);
    assert!(delays.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn a_decoder_failing_before_its_first_picture_gives_way_to_the_next() {
    // The error comes with the picture request, not with the packet.
    let mut ctx = container::<30, 1>();
    add_decoder::<FAIL_RECEIVE, 30>(&mut ctx, 30, caps(30, false));
    add_decoder::<OK, 31>(&mut ctx, 30, caps(31, false));
    let file = open(&ctx, 30, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [31; 3]);
    assert_eq!((built(31), sent(31)), (1, 3));

    // The error comes at the end of the stream: the next candidate is
    // handed every packet, then the flush.
    let mut ctx = container::<32, 1>();
    add_decoder::<FAIL_FLUSH, 32>(&mut ctx, 32, caps(32, false));
    add_decoder::<OK, 33>(&mut ctx, 32, caps(33, false));
    let file = open(&ctx, 32, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [33; 3]);
    assert_eq!((sent(32), built(33), sent(33)), (3, 1, 3));
}

#[test]
fn a_working_decoder_leaves_the_others_unbuilt() {
    let mut ctx = container::<40, 1>();
    add_decoder::<OK, 40>(&mut ctx, 40, caps(40, false));
    add_decoder::<OK, 41>(&mut ctx, 40, caps(41, false));
    let file = open(&ctx, 40, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [40; 3]);
    assert_eq!((built(40), sent(40)), (1, 3));
    assert_eq!((built(41), sent(41)), (0, 0));
}

#[test]
fn a_decoder_that_produced_a_picture_is_not_replaced() {
    let mut ctx = container::<50, 1>();
    add_decoder::<OK_THEN_FAIL, 50>(&mut ctx, 50, caps(50, false));
    add_decoder::<OK, 51>(&mut ctx, 50, caps(51, false));
    let e = core_error(open(&ctx, 50, OpenOptions::new()));
    assert!(matches!(&e, Error::InvalidData(m) if *m == message(OK_THEN_FAIL, 50)));
    assert_eq!(built(51), 0);
    // The pictures before the error are still there for a caller that
    // asks for no more.
    let file = open(&ctx, 50, OpenOptions::new().with_max_frames(1)).unwrap();
    assert_eq!(decoded_by(&file), [50]);
    assert_eq!(built(51), 0);
}

#[test]
fn lower_priority_value_is_tried_first_within_a_class() {
    let mut ctx = container::<60, 1>();
    add_decoder::<OK, 60>(&mut ctx, 60, caps(60, false));
    add_decoder::<OK, 61>(&mut ctx, 60, caps(61, false).with_priority(50));
    let file = open(&ctx, 60, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [61; 3]);
    assert_eq!(built(60), 0);
}

#[test]
fn hardware_decoders_are_skipped_unless_asked_for() {
    // Registered first and ranked ahead, as a bridge is.
    let mut ctx = container::<70, 1>();
    add_decoder::<OK, 70>(&mut ctx, 70, caps(70, true));
    add_decoder::<OK, 71>(&mut ctx, 70, caps(71, false));

    let file = open(&ctx, 70, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [71; 3]);
    assert_eq!(built(70), 0);
    let only = OpenOptions::new().with_hardware(HardwarePolicy::SoftwareOnly);
    assert_eq!(decoded_by(&open(&ctx, 70, only).unwrap()), [71; 3]);
    assert_eq!(built(70), 0);

    let first = OpenOptions::new().with_hardware(HardwarePolicy::HardwareFirst);
    assert_eq!(decoded_by(&open(&ctx, 70, first).unwrap()), [70; 3]);
    let only = OpenOptions::new().with_hardware(HardwarePolicy::HardwareOnly);
    assert_eq!(decoded_by(&open(&ctx, 70, only).unwrap()), [70; 3]);
    assert_eq!((built(70), built(71)), (2, 2));
}

#[test]
fn hardware_is_the_fallback_by_default_and_software_under_hardware_first() {
    // Software refuses the stream: the bridge decodes it.
    let mut ctx = container::<80, 1>();
    add_decoder::<OK, 80>(&mut ctx, 80, caps(80, true));
    add_decoder::<FAIL_SEND, 81>(&mut ctx, 80, caps(81, false));
    let file = open(&ctx, 80, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [80; 3]);
    assert_eq!((sent(81), sent(80)), (1, 3));
    // Not when hardware is excluded: the software error.
    let only = OpenOptions::new().with_hardware(HardwarePolicy::SoftwareOnly);
    let e = core_error(open(&ctx, 80, only));
    assert!(matches!(&e, Error::Unsupported(m) if *m == message(FAIL_SEND, 81)));

    // The bridge refuses the stream: software decodes it.
    let mut ctx = container::<82, 1>();
    add_decoder::<FAIL_SEND, 82>(&mut ctx, 82, caps(82, true));
    add_decoder::<OK, 83>(&mut ctx, 82, caps(83, false));
    let first = OpenOptions::new().with_hardware(HardwarePolicy::HardwareFirst);
    let file = open(&ctx, 82, first).unwrap();
    assert_eq!(decoded_by(&file), [83; 3]);
    assert_eq!((sent(82), sent(83)), (1, 3));
    let only = OpenOptions::new().with_hardware(HardwarePolicy::HardwareOnly);
    let e = core_error(open(&ctx, 82, only));
    assert!(matches!(&e, Error::Unsupported(m) if *m == message(FAIL_SEND, 82)));
}

#[test]
fn a_policy_that_admits_no_registered_decoder_is_an_error() {
    let mut ctx = container::<90, 1>();
    add_decoder::<OK, 90>(&mut ctx, 90, caps(90, true));
    // A codec only a bridge decodes opens by default…
    assert_eq!(
        decoded_by(&open(&ctx, 90, OpenOptions::new()).unwrap()),
        [90; 3]
    );
    // …and says why it does not when hardware is excluded.
    let only = OpenOptions::new().with_hardware(HardwarePolicy::SoftwareOnly);
    let e = core_error(open(&ctx, 90, only));
    assert!(matches!(&e, Error::Unsupported(m) if m.contains("no software decoder")));

    let mut ctx = container::<91, 1>();
    add_decoder::<OK, 91>(&mut ctx, 91, caps(91, false));
    let only = OpenOptions::new().with_hardware(HardwarePolicy::HardwareOnly);
    let e = core_error(open(&ctx, 91, only));
    assert!(matches!(&e, Error::Unsupported(m) if m.contains("no hardware decoder")));
    assert_eq!(built(91), 0);

    // No decoder at all stays "no image".
    let ctx = container::<92, 1>();
    assert!(matches!(
        open(&ctx, 92, OpenOptions::new()),
        Err(ImageError::NoImage(_))
    ));
}

#[test]
fn when_every_decoder_fails_the_error_is_the_documented_one() {
    let all = OpenOptions::new().with_hardware(HardwarePolicy::HardwareFirst);

    // Software over hardware, data over refusal, first over later:
    // the hardware stub's data error (tried first) and the first
    // software stub's refusal lose to the second software stub's data
    // error; the third software stub's comes later.
    let mut ctx = container::<100, 1>();
    add_decoder::<BAD_DATA, 100>(&mut ctx, 100, caps(100, true));
    add_decoder::<REFUSE, 101>(&mut ctx, 100, caps(101, false));
    add_decoder::<BAD_DATA, 102>(&mut ctx, 100, caps(102, false));
    add_decoder::<BAD_DATA, 103>(&mut ctx, 100, caps(103, false));
    for opts in [all.clone(), OpenOptions::new()] {
        let e = core_error(open(&ctx, 100, opts));
        assert!(
            matches!(&e, Error::InvalidData(m) if *m == message(BAD_DATA, 102)),
            "{e:?}"
        );
    }
    // Each was tried once per open, on the first packet only.
    assert_eq!((sent(100), sent(102), sent(103)), (2, 2, 2));

    // Refusals only: the first software one, whatever the bridge said
    // and wherever it was tried.
    let mut ctx = container::<104, 1>();
    add_decoder::<BAD_DATA, 104>(&mut ctx, 104, caps(104, true));
    add_decoder::<FAIL_SEND, 105>(&mut ctx, 104, caps(105, false));
    add_decoder::<REFUSE, 106>(&mut ctx, 104, caps(106, false));
    for opts in [all.clone(), OpenOptions::new()] {
        let e = core_error(open(&ctx, 104, opts));
        assert!(
            matches!(&e, Error::Unsupported(m) if *m == message(FAIL_SEND, 105)),
            "{e:?}"
        );
    }

    // No software candidate: the hardware ones speak, by the same rule.
    let mut ctx = container::<107, 1>();
    add_decoder::<REFUSE, 107>(&mut ctx, 107, caps(107, true));
    add_decoder::<FAIL_RECEIVE, 108>(&mut ctx, 107, caps(108, true));
    let e = core_error(open(&ctx, 107, OpenOptions::new()));
    assert!(
        matches!(&e, Error::Other(m) if *m == message(FAIL_RECEIVE, 108)),
        "{e:?}"
    );

    // Construction refusals alone are reported too, not "no image".
    let mut ctx = container::<109, 1>();
    add_decoder::<REFUSE, 109>(&mut ctx, 109, caps(109, false));
    let e = core_error(open(&ctx, 109, OpenOptions::new()));
    assert!(matches!(&e, Error::Unsupported(m) if *m == message(REFUSE, 109)));
}

#[test]
fn a_refused_stream_is_an_error_only_ahead_of_the_first_picture() {
    // Stream 0 has a decoder that refuses it, stream 1 decodes: the
    // file's first picture would be stream 1's — refused instead.
    let mut ctx = container::<110, 2>();
    add_decoder::<REFUSE, 110>(&mut ctx, 110, caps(110, false));
    add_decoder::<OK, 111>(&mut ctx, 111, caps(111, false));
    let e = core_error(open(&ctx, 110, OpenOptions::new()));
    assert!(matches!(&e, Error::Unsupported(m) if *m == message(REFUSE, 110)));

    // The other way round the file opens on stream 0's pictures.
    let mut ctx = container::<112, 2>();
    add_decoder::<OK, 112>(&mut ctx, 112, caps(112, false));
    add_decoder::<REFUSE, 113>(&mut ctx, 113, caps(113, false));
    let file = open(&ctx, 112, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [112; 3]);

    // A stream nobody decodes is skipped wherever it is.
    let mut ctx = container::<114, 2>();
    add_decoder::<OK, 115>(&mut ctx, 115, caps(115, false));
    let file = open(&ctx, 114, OpenOptions::new()).unwrap();
    assert_eq!(decoded_by(&file), [115; 3]);
    assert!(file.iter().all(|i| i.stream() == 1));
}

fn picture() -> Image {
    Image::from_rgb8(1, 1, vec![1, 2, 3]).unwrap()
}

/// Encode one picture as the codec-only format `pick<c>`: the bytes
/// are the tag of the stub that encoded it.
fn encoded_by(ctx: &RuntimeContext, c: usize, opts: &SaveOptions) -> crate::Result<Vec<u8>> {
    encode(ctx, &picture(), &codec(c), opts)
}

#[test]
fn an_encoder_that_refuses_gives_way_to_the_next() {
    let opts = SaveOptions::default();
    // At construction.
    let mut ctx = RuntimeContext::new();
    add_encoder::<REFUSE, 120>(&mut ctx, 120, caps(120, false));
    add_encoder::<OK, 121>(&mut ctx, 120, caps(121, false));
    assert_eq!(encoded_by(&ctx, 120, &opts).unwrap(), [121]);
    assert_eq!((built(121), sent(121)), (1, 1));

    // On its first frame.
    let mut ctx = RuntimeContext::new();
    add_encoder::<FAIL_SEND, 122>(&mut ctx, 122, caps(122, false));
    add_encoder::<OK, 123>(&mut ctx, 122, caps(123, false));
    assert_eq!(encoded_by(&ctx, 122, &opts).unwrap(), [123]);
    assert_eq!((sent(122), built(123), sent(123)), (1, 1, 1));

    // By producing nothing.
    let mut ctx = RuntimeContext::new();
    add_encoder::<NO_OUTPUT, 124>(&mut ctx, 124, caps(124, false));
    add_encoder::<OK, 125>(&mut ctx, 124, caps(125, false));
    assert_eq!(encoded_by(&ctx, 124, &opts).unwrap(), [125]);

    // A working one leaves the next unbuilt.
    let mut ctx = RuntimeContext::new();
    add_encoder::<OK, 126>(&mut ctx, 126, caps(126, false));
    add_encoder::<OK, 127>(&mut ctx, 126, caps(127, false));
    assert_eq!(encoded_by(&ctx, 126, &opts).unwrap(), [126]);
    assert_eq!((built(126), sent(126), built(127)), (1, 1, 0));
}

#[test]
fn hardware_encoders_are_skipped_unless_asked_for() {
    let mut ctx = RuntimeContext::new();
    add_encoder::<OK, 130>(
        &mut ctx,
        130,
        caps(130, true).with_pixel_formats(vec![PixelFormat::Rgba]),
    );
    add_encoder::<OK, 131>(
        &mut ctx,
        130,
        caps(131, false).with_pixel_formats(vec![PixelFormat::Gray8]),
    );
    let name = codec(130);

    let opts = SaveOptions::default();
    assert_eq!(encoded_by(&ctx, 130, &opts).unwrap(), [131]);
    assert_eq!(built(130), 0);
    // The target describes the encoder that is used.
    let target = resolve_target(&ctx, &name, &opts).unwrap();
    assert_eq!(target.accepted_pixel_formats(), [PixelFormat::Gray8]);

    let opts = SaveOptions::default().with_hardware(HardwarePolicy::HardwareFirst);
    assert_eq!(encoded_by(&ctx, 130, &opts).unwrap(), [130]);
    let target = resolve_target(&ctx, &name, &opts).unwrap();
    assert_eq!(target.accepted_pixel_formats(), [PixelFormat::Rgba]);

    // A policy that admits nothing registered: unsupported, by name.
    let mut ctx = RuntimeContext::new();
    add_encoder::<OK, 132>(&mut ctx, 132, caps(132, true));
    assert_eq!(
        encoded_by(&ctx, 132, &SaveOptions::default()).unwrap(),
        [132]
    );
    let opts = SaveOptions::default().with_hardware(HardwarePolicy::SoftwareOnly);
    match encoded_by(&ctx, 132, &opts) {
        Err(ImageError::Unsupported(m)) => assert!(m.contains("no software encoder"), "{m}"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    assert!(resolve_target(&ctx, &codec(132), &opts).is_err());
}

#[test]
fn when_every_encoder_fails_the_error_is_the_documented_one() {
    // Software over hardware, data over refusal.
    let mut ctx = RuntimeContext::new();
    add_encoder::<BAD_DATA, 140>(&mut ctx, 140, caps(140, true));
    add_encoder::<REFUSE, 141>(&mut ctx, 140, caps(141, false));
    add_encoder::<BAD_DATA, 142>(&mut ctx, 140, caps(142, false));
    // One layout, so the error is that attempt's.
    let opts = SaveOptions::default().with_pixel_format(PixelFormat::Rgb24);
    for opts in [
        opts.clone(),
        opts.with_hardware(HardwarePolicy::HardwareFirst),
    ] {
        let e = core_error(encoded_by(&ctx, 140, &opts));
        assert!(
            matches!(&e, Error::InvalidData(m) if *m == message(BAD_DATA, 142)),
            "{e:?}"
        );
    }
}
