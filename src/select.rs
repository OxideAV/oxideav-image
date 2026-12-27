//! Choosing a codec implementation among the registered ones.
//!
//! A codec id can have several implementations in the registry — the
//! pure-Rust one and, on some hosts, a hardware bridge. The registry
//! keeps them in registration order and states two facts about each:
//! `CodecCapabilities::priority` (lower is preferred) and
//! `CodecCapabilities::hardware_accelerated`. The gateway walks them
//! in the order [`ranked`] gives and falls back to the next one when
//! an implementation refuses the stream, at construction or at any
//! point before it has produced its first picture (decoders) or packet
//! (encoders). The rule callers see is on [`HardwarePolicy`].

use std::collections::VecDeque;

use oxideav_core::{
    CodecId, CodecImplementation, CodecParameters, CodecRegistry, Decoder, Error as CoreError,
    ExecutionContext, Frame, Packet,
};

/// The part hardware-accelerated codec implementations play when the
/// gateway picks a decoder ([`crate::OpenOptions::hardware`]) or an
/// encoder ([`crate::SaveOptions::hardware`]).
///
/// # Selection
///
/// Every implementation the registry holds for the codec is a
/// candidate, unless the policy excludes its class. Candidates are
/// tried in this order: the class the policy prefers first (software
/// by default), then ascending `CodecCapabilities::priority`, then
/// registration order; an implementation whose declared limits
/// (`max_width`, `max_height`, …) do not take the stream goes after
/// every one that does. The first candidate that works is used.
///
/// A candidate that fails **before it has produced anything** — its
/// factory refuses the parameters, or it returns an error on a packet
/// (frame, for an encoder) or at the flush while no picture (packet)
/// has come out of it — is dropped and the next one starts over on the
/// same input. Once a candidate has produced output it is never
/// swapped: a later error is the file's.
///
/// # When every candidate fails
///
/// The error returned is one of the candidates' own, chosen so that
/// the verdict on a file does not depend on which hardware bridges the
/// host has:
///
/// 1. the errors of the **software** candidates are considered, those
///    of hardware candidates only when no software candidate was tried;
/// 2. among those, an error that describes the data (`InvalidData`)
///    wins over any other, and any other over a refusal
///    (`Unsupported`, "not found");
/// 3. ties go to the candidate tried first.
///
/// A codec with no registered implementation at all is not an error of
/// this kind: such a stream is skipped on open (and a file with nothing
/// else is [`crate::ImageError::NoImage`]); a save reports
/// [`crate::ImageError::Unsupported`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HardwarePolicy {
    /// Software implementations first; hardware ones only as a
    /// fallback when no software implementation takes the stream. The
    /// default: output does not depend on the host's hardware as long
    /// as a software implementation handles the file.
    #[default]
    SoftwareFirst,
    /// Software implementations only; hardware ones are never
    /// constructed.
    SoftwareOnly,
    /// Hardware implementations first, software ones as the fallback.
    HardwareFirst,
    /// Hardware implementations only; no software fallback.
    HardwareOnly,
}

impl HardwarePolicy {
    /// Whether an implementation of this class is a candidate.
    fn admits(self, hardware: bool) -> bool {
        match self {
            HardwarePolicy::SoftwareFirst | HardwarePolicy::HardwareFirst => true,
            HardwarePolicy::SoftwareOnly => !hardware,
            HardwarePolicy::HardwareOnly => hardware,
        }
    }

    /// `false` for the class tried first.
    fn defers(self, hardware: bool) -> bool {
        match self {
            HardwarePolicy::SoftwareFirst | HardwarePolicy::SoftwareOnly => hardware,
            HardwarePolicy::HardwareFirst | HardwarePolicy::HardwareOnly => !hardware,
        }
    }
}

/// Which factory of an implementation a lookup is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Decode,
    Encode,
}

impl Side {
    fn has(self, imp: &CodecImplementation) -> bool {
        match self {
            Side::Decode => imp.make_decoder.is_some(),
            Side::Encode => imp.make_encoder.is_some(),
        }
    }
}

/// The candidates for `id` under `policy`, in the order they are
/// tried (see [`HardwarePolicy`]). `params`, when the stream is known,
/// moves implementations whose declared limits do not take it to the
/// end; without it only class and priority rank.
pub(crate) fn ranked<'r>(
    reg: &'r CodecRegistry,
    id: &CodecId,
    params: Option<&CodecParameters>,
    policy: HardwarePolicy,
    side: Side,
) -> Vec<&'r CodecImplementation> {
    let mut v: Vec<&CodecImplementation> = reg
        .implementations(id)
        .iter()
        .filter(|i| side.has(i) && policy.admits(i.caps.hardware_accelerated))
        .collect();
    // The usual case: nothing to order.
    if v.len() > 1 {
        // Stable: registration order breaks ties.
        v.sort_by_key(|i| {
            (
                params.is_some_and(|p| !i.caps.fits_params(p, side == Side::Encode)),
                policy.defers(i.caps.hardware_accelerated),
                i.caps.priority,
            )
        });
    }
    v
}

/// The implementation tried first for `id` under `policy`: the one
/// whose declarations (accepted layouts, option schema, embedded blob
/// kinds) describe what a save will be handed to.
pub(crate) fn preferred<'r>(
    reg: &'r CodecRegistry,
    id: &CodecId,
    policy: HardwarePolicy,
    side: Side,
) -> Option<&'r CodecImplementation> {
    ranked(reg, id, None, policy, side).into_iter().next()
}

/// The error for a codec that has implementations on `side`, none of
/// which `policy` admits.
pub(crate) fn excluded(id: &CodecId, policy: HardwarePolicy, side: Side) -> CoreError {
    let (what, class) = (
        match side {
            Side::Decode => "decoder",
            Side::Encode => "encoder",
        },
        match policy {
            HardwarePolicy::HardwareOnly => "hardware",
            _ => "software",
        },
    );
    CoreError::unsupported(format!(
        "codec '{id}' has no {class} {what} registered and the hardware policy \
         ({policy:?}) admits no other"
    ))
}

/// How much an error says about the data: lower wins the verdict.
pub(crate) fn core_rank(e: &CoreError) -> u8 {
    match e {
        CoreError::InvalidData(_) => 0,
        CoreError::Unsupported(_) | CoreError::CodecNotFound(_) | CoreError::FormatNotFound(_) => 2,
        _ => 1,
    }
}

/// The error reported when every candidate failed (the rule on
/// [`HardwarePolicy`]). `failures` holds `(hardware, error)` in the
/// order the candidates were tried; `None` when it is empty.
pub(crate) fn verdict<E>(mut failures: Vec<(bool, E)>, rank: impl Fn(&E) -> u8) -> Option<E> {
    let software = failures.iter().any(|(hw, _)| !hw);
    // `min_by_key` keeps the first of equal minima.
    let pick = failures
        .iter()
        .enumerate()
        .filter(|(_, (hw, _))| !(software && *hw))
        .min_by_key(|(_, (_, e))| rank(e))
        .map(|(i, _)| i)?;
    Some(failures.swap_remove(pick).1)
}

/// What a decoder of one stream is built from.
pub(crate) struct DecoderRecipe {
    /// The stream's parameters with the caller's decoder options.
    pub(crate) params: CodecParameters,
    /// The execution budget as a `threads` option, set on the
    /// implementations whose schema declares one; `None` when the
    /// caller set the option.
    pub(crate) threads: Option<String>,
    /// Ask for the stored layers of an animation: the `layers` option
    /// ([`LAYERS_OPTION`]) is set on the implementations whose schema
    /// declares it; the others decode as they always do.
    pub(crate) layers: bool,
    pub(crate) execution: ExecutionContext,
}

/// The decoder option a format crate declares when its decoder can
/// hand out an animation's frames as they are stored — sub-rectangles
/// with the `image-layer` record — instead of composited canvases. A
/// boolean, off by default.
pub(crate) const LAYERS_OPTION: &str = "layers";

/// Whether `imp`'s decoder option schema declares `name`.
fn decoder_declares(imp: &CodecImplementation, name: &str) -> bool {
    imp.decoder_options_schema
        .is_some_and(|schema| schema.iter().any(|f| f.name == name))
}

/// Whether a decoder registered for `id` declares the option `name`.
pub(crate) fn any_decoder_declares(reg: &CodecRegistry, id: &CodecId, name: &str) -> bool {
    reg.implementations(id)
        .iter()
        .any(|i| i.make_decoder.is_some() && decoder_declares(i, name))
}

impl DecoderRecipe {
    fn build(&self, imp: &CodecImplementation) -> Result<Box<dyn Decoder>, CoreError> {
        let Some(factory) = imp.make_decoder else {
            return Err(CoreError::CodecNotFound(format!(
                "'{}' has no decoder",
                imp.caps.implementation
            )));
        };
        // The gateway's own knobs go to the implementations that
        // declare them; without any the stream's parameters are used
        // as they are.
        let threads = self
            .threads
            .as_ref()
            .filter(|_| decoder_declares(imp, "threads"));
        let layers = self.layers && decoder_declares(imp, LAYERS_OPTION);
        let mut dec = if threads.is_some() || layers {
            let mut params = self.params.clone();
            if let Some(n) = threads {
                params.options = params.options.set("threads", n.clone());
            }
            if layers {
                params.options = params.options.set(LAYERS_OPTION, "true");
            }
            factory(&params)?
        } else {
            factory(&self.params)?
        };
        dec.set_execution_context(&self.execution);
        Ok(dec)
    }
}

fn id_of(recipe: &DecoderRecipe) -> &CodecId {
    &recipe.params.codec_id
}

/// Packets kept for a restart while a decoder has produced no picture;
/// a decoder that took this many without failing is kept as is.
const REPLAY_PACKETS: usize = 64;

/// The decoder of one stream: the first candidate that constructs,
/// replaced by the next one — restarted on the packets sent so far —
/// when it fails before its first picture.
///
/// With a single candidate nothing is kept and every call goes
/// straight to the decoder.
pub(crate) struct StreamDecoder<'r> {
    current: Box<dyn Decoder>,
    current_hw: bool,
    /// Candidates not tried yet, in order.
    rest: VecDeque<&'r CodecImplementation>,
    recipe: DecoderRecipe,
    /// The packets sent so far, while a restart is still possible.
    replay: Vec<Packet>,
    /// Frames a restarted decoder produced from the replayed packets.
    ready: VecDeque<Frame>,
    /// An error a restarted decoder returned after a picture, handed
    /// out once `ready` is empty.
    deferred: Option<CoreError>,
    flushed: bool,
    /// The implementation is final: a picture came out of it, or it
    /// took `REPLAY_PACKETS` packets.
    decided: bool,
    swapped: bool,
    failures: Vec<(bool, CoreError)>,
}

impl<'r> StreamDecoder<'r> {
    /// The first candidate for the recipe's codec that constructs.
    /// `Ok(None)`: no decoder is registered for the codec. `Err`: the
    /// policy excludes every registered one, or every candidate's
    /// factory refused (the verdict of [`HardwarePolicy`]).
    pub(crate) fn open(
        reg: &'r CodecRegistry,
        recipe: DecoderRecipe,
        policy: HardwarePolicy,
    ) -> Result<Option<Self>, CoreError> {
        let id = &recipe.params.codec_id;
        let mut rest: VecDeque<&CodecImplementation> =
            ranked(reg, id, Some(&recipe.params), policy, Side::Decode).into();
        if rest.is_empty() {
            return if reg.has_decoder(id) {
                Err(excluded(id, policy, Side::Decode))
            } else {
                Ok(None)
            };
        }
        let mut failures = Vec::new();
        while let Some(imp) = rest.pop_front() {
            let hw = imp.caps.hardware_accelerated;
            match recipe.build(imp) {
                Ok(current) => {
                    return Ok(Some(Self {
                        current,
                        current_hw: hw,
                        rest,
                        recipe,
                        replay: Vec::new(),
                        ready: VecDeque::new(),
                        deferred: None,
                        flushed: false,
                        decided: false,
                        swapped: false,
                        failures,
                    }));
                }
                Err(e) => failures.push((hw, e)),
            }
        }
        Err(verdict(failures, core_rank)
            .unwrap_or_else(|| excluded(id_of(&recipe), policy, Side::Decode)))
    }

    /// The decoder in use.
    pub(crate) fn decoder(&self) -> &dyn Decoder {
        &*self.current
    }

    /// Whether the decoder was replaced since the last call: what the
    /// caller read from the previous one (its output parameters) no
    /// longer describes the stream.
    pub(crate) fn take_swapped(&mut self) -> bool {
        std::mem::take(&mut self.swapped)
    }

    fn decide(&mut self) {
        self.decided = true;
        self.replay = Vec::new();
    }

    pub(crate) fn send_packet(&mut self, pkt: Packet) -> Result<(), CoreError> {
        let sent = self.current.send_packet(&pkt);
        if self.decided {
            return sent;
        }
        if !self.rest.is_empty() {
            self.replay.push(pkt);
        }
        match sent {
            Ok(()) => {
                if self.replay.len() >= REPLAY_PACKETS {
                    self.decide();
                }
                Ok(())
            }
            Err(e) => self.fail_over(e),
        }
    }

    pub(crate) fn receive_frame(&mut self) -> Result<Frame, CoreError> {
        loop {
            if let Some(frame) = self.ready.pop_front() {
                return Ok(self.note(frame));
            }
            if let Some(e) = self.deferred.take() {
                return Err(e);
            }
            match self.current.receive_frame() {
                Ok(frame) => return Ok(self.note(frame)),
                Err(e @ (CoreError::NeedMore | CoreError::Eof)) => return Err(e),
                Err(e) if self.decided => return Err(e),
                Err(e) => self.fail_over(e)?,
            }
        }
    }

    /// Signal the end of the stream. An error from a decoder that is
    /// final is not reported (what it still holds is drained all the
    /// same); one from a decoder that has produced nothing moves on to
    /// the next candidate.
    pub(crate) fn flush(&mut self) -> Result<(), CoreError> {
        self.flushed = true;
        match self.current.flush() {
            Ok(()) => Ok(()),
            Err(_) if self.decided || (self.rest.is_empty() && self.failures.is_empty()) => Ok(()),
            Err(e) => self.fail_over(e),
        }
    }

    fn note(&mut self, frame: Frame) -> Frame {
        if !self.decided && !frame.is_stream_params() {
            self.decide();
        }
        frame
    }

    /// The decoder in use failed with `e` before producing a picture:
    /// restart on the next candidate that takes everything sent so far.
    fn fail_over(&mut self, e: CoreError) -> Result<(), CoreError> {
        self.failures.push((self.current_hw, e));
        self.ready.clear();
        'candidates: while let Some(imp) = self.rest.pop_front() {
            let hw = imp.caps.hardware_accelerated;
            let mut dec = match self.recipe.build(imp) {
                Ok(dec) => dec,
                Err(e) => {
                    self.failures.push((hw, e));
                    continue;
                }
            };
            let mut ready: VecDeque<Frame> = VecDeque::new();
            let mut deferred = None;
            let mut picture = false;
            let steps = self
                .replay
                .iter()
                .map(Some)
                .chain(self.flushed.then_some(None));
            for step in steps {
                let fed = match step {
                    Some(pkt) => dec.send_packet(pkt),
                    None => dec.flush(),
                };
                let outcome = fed.and_then(|()| collect(dec.as_mut(), &mut ready, &mut picture));
                if let Err(e) = outcome {
                    if !picture {
                        self.failures.push((hw, e));
                        continue 'candidates;
                    }
                    // It produced a picture: it is the implementation,
                    // and the error is the stream's.
                    deferred = Some(e);
                    break;
                }
            }
            self.current = dec;
            self.current_hw = hw;
            self.swapped = true;
            self.ready = ready;
            self.deferred = deferred;
            if picture {
                self.decide();
            }
            return Ok(());
        }
        self.decide();
        Err(verdict(std::mem::take(&mut self.failures), core_rank)
            .unwrap_or_else(|| CoreError::other("every decoder candidate failed")))
    }
}

/// Pull what `dec` has ready into `out`, noting whether a picture is
/// among it.
fn collect(
    dec: &mut dyn Decoder,
    out: &mut VecDeque<Frame>,
    picture: &mut bool,
) -> Result<(), CoreError> {
    loop {
        match dec.receive_frame() {
            Ok(frame) => {
                *picture |= !frame.is_stream_params();
                out.push_back(frame);
            }
            Err(CoreError::NeedMore | CoreError::Eof) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}
