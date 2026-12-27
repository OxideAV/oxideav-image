//! # oxideav-image
//!
//! The image gateway of the oxideav framework — Layer 2 of the
//! image-crate API (`IMAGE_CRATE_API.md` in the `oxideav-workspace`
//! repository).
//!
//! Every oxideav image-format crate (`oxideav-png`, `oxideav-mjpeg`,
//! `oxideav-heif`, …) can be used on its own with its small standalone
//! API. This crate is the other half: one entry point that opens **any**
//! registered format through the framework's registries, hands back the
//! picture in its native layout as an [`Image`], and converts it to the
//! raw `Vec<u8>` views Rust image consumers expect — plus the reverse
//! direction, [`encode`] / [`save`] by format name or file extension.
//!
//! The application registers the formats it wants; the gateway only
//! consumes the registry and depends on no format crate:
//!
//! ```ignore
//! let mut ctx = oxideav_core::RuntimeContext::new();
//! oxideav_meta::register_all(&mut ctx);           // or just the crates you need
//!
//! let file = oxideav_image::open(&ctx, "photo.heic")?;
//! let img = file.primary();
//! let rgba: Vec<u8> = img.to_rgba8()?;             // tightly packed, 4 bytes/pixel
//! let (w, h, fmt) = (img.width(), img.height(), img.format());
//!
//! for frame in &file { let _ = (frame.delay(), frame.timestamp()); } // sequences, pages
//! let (icc, exif) = (img.icc(), img.exif());    // metadata blobs, frame over stream
//!
//! oxideav_image::save(&ctx, img, "out.png", &SaveOptions::default())?;
//! let heic = oxideav_image::encode(&ctx, img, "heic", &SaveOptions::new().with_option("qp", "20"))?;
//! let apng = oxideav_image::encode_frames(&ctx, file.frames(), "png", &SaveOptions::default())?;
//! ```
//!
//! Animations are layer sequences: every [`Image`] carries its page
//! geometry, delay, [`Dispose`] and [`Blend`], and [`layers`] holds the
//! format-independent operations on a frame list — coalesce, the exact
//! frame optimiser, compare / deconstruct, flatten / mosaic / merge,
//! append, page, delay and selection edits — at 8-bit, 16-bit and
//! float depth ([`layers::LayerSequence`] bundles a list with its
//! canvas, background and loop count). [`LayerRecord`] is how a layer
//! travels through the registry.
//!
//! Resolution, the pixel-format ladder, the timing rule, the layer
//! model, limits and the error table are documented in the README.
//!
//! `oxideav-meta` resolves only inside the workspace, which is why the
//! registration step is the caller's: this crate stays publishable and
//! lean (`oxideav-core` + `oxideav-pixfmt`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod adapt;
mod error;
mod image;
mod ladder;
mod layer;
pub mod layers;
mod open;
mod save;
mod select;

#[cfg(test)]
mod fixture;
// Spawns a process: not under Miri.
#[cfg(all(test, not(miri)))]
mod layer_blackbox_tests;
#[cfg(test)]
mod layer_exact_tests;
#[cfg(test)]
mod layer_registry_tests;
#[cfg(test)]
mod layer_tests;
#[cfg(test)]
mod meta_tests;
#[cfg(test)]
mod params_tests;
#[cfg(test)]
mod select_tests;
#[cfg(test)]
mod stream_params_tests;
#[cfg(test)]
mod tests;

pub use error::{Error, ImageError, Result};
pub use image::Image;
pub use layer::{
    BACKGROUND_COLOR_KEY, Blend, Dispose, LayerRecord, Page, format_background, parse_background,
};
pub use layers::{LayerSequence, OptimizeOptions};
pub use open::{
    ImageFile, OpenOptions, decode_bytes, decode_bytes_with, decode_reader, decode_vec,
    decode_vec_with, open, open_with, opens_layers,
};
pub use save::{
    DEFAULT_DELAY, EncodeTarget, Encoded, FormatSupport, MetadataSupport, SaveOptions, can_encode,
    can_open, codec_only_formats, encode, encode_detailed, encode_frames, encoder_options,
    encodes_layers, resolve_target, save, save_detailed, support,
};
pub use select::HardwarePolicy;

/// Re-exported for convenience: the framework's pixel layouts and colour
/// description, which [`Image`] reports, the metadata-blob types its
/// `icc()` / `exif()` / `xmp()` / `blob()` accessors are built on, and
/// the execution budget [`OpenOptions`] / [`SaveOptions`] hand to codecs.
pub use oxideav_core::{
    BlobKind, ColorSignal, ExecutionContext, MetadataBlob, PixelFormat, RuntimeContext,
};
