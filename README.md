# oxideav-image

Image gateway for the [oxideav](https://github.com/OxideAV/oxideav-workspace)
framework — open, decode, convert and save still images and image
sequences through the registered format crates, with raw RGB / RGBA
`Vec<u8>` in and out.

This is **Layer 2** of the image-crate API described in the workspace's
[`IMAGE_CRATE_API.md`](https://github.com/OxideAV/oxideav-workspace/blob/master/IMAGE_CRATE_API.md).
Layer 1 is the format crate's own API. For example,
`oxideav_png::decode_rgba8` works without `oxideav-core`.
HEIF and AVIF require their `registry` feature for pixel codecs.
Layer 2 is one entry point over *every* registered format, for
applications that already run the framework: the same probe → demuxer →
decoder resolution every framework path uses, and the same encoder →
muxer path back.

The crate depends on `oxideav-core` and `oxideav-pixfmt` only. The
application registers the formats it wants (normally
`oxideav_meta::register_all`); `oxideav-meta` resolves only inside the
workspace, which is what lets this crate publish on its own.

[Engineering notes](ENGINEERING.md) cover format resolution, native pixel layouts, layer operations, timing and metadata preservation.

## Installation

Register each format you need. This example opens HEIF input and
writes PNG and JPEG in addition to HEIF.

```toml
[dependencies]
oxideav-image = "0.0.7"
oxideav-core = "0.3"
oxideav-heif = "0.0.15"
oxideav-png = "0.1.14"
oxideav-mjpeg = "0.1.16"
```

## Usage

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use oxideav_image::{open, save, encode, encode_frames, encode_detailed, Image, OpenOptions, SaveOptions};

    let mut ctx = oxideav_core::RuntimeContext::new();
    oxideav_heif::register(&mut ctx);
    oxideav_png::register(&mut ctx);
    oxideav_mjpeg::register(&mut ctx);

    let file = open(&ctx, "photo.heic")?;          // probe → demuxer → decoder, via the registry
    let img = file.primary();                      // native layout, e.g. Yuv420P
    let rgba: Vec<u8> = img.to_rgba8()?;           // tightly packed, 4 bytes per pixel
    println!("{}x{} {:?} {:?}", img.width(), img.height(), img.format(), img.color_signal());

    for frame in &file {                           // animations, sequences, pages
        println!("{:?} at {:?}", frame.delay(), frame.timestamp());
    }

    save(&ctx, img, "out.png", &SaveOptions::default())?;
    let heic = encode(&ctx, img, "heic", &SaveOptions::new().with_option("qp", "20"))?;

    if img.width() >= 256 && img.height() >= 256 {
        let thumb = img.crop(0, 0, 256, 256)?;
    }
    let apng = encode_frames(&ctx, file.frames(), "png", &SaveOptions::default())?;

    if let Some(icc) = img.icc() { /* hand the profile to colour management */ }
    let bare = encode(&ctx, img, "jpg", &SaveOptions::new().without_metadata())?;
    let done = encode_detailed(&ctx, file.frames(), "png", &SaveOptions::default())?;
    println!("kept {:?}, no field for {:?}", done.metadata_written(), done.metadata_dropped());
    let indexed = Image::from_indexed(2, 1, vec![0, 1], &[[255, 0, 0, 255], [0, 0, 0, 0]])?;
    assert_eq!(indexed.to_rgba8()?[7], 0);           // palette alpha reaches the RGBA view
    Ok(())
}
```

## Animations and layers

A multi-frame file is a layer sequence: what the animation states once
— canvas, background colour, loop count — and per frame its offset on
the canvas, delay, disposal and blending.

`open` gives an animation as it is displayed: every frame the whole
canvas, ready to show. `OpenOptions::with_layers(true)` gives it as it
is stored: every frame the file's own rectangle, with its offset,
disposal and blending.

```rust
use oxideav_image::{LayerSequence, OpenOptions, OptimizeOptions, SaveOptions, open, open_with};

let ctx = oxideav_core::RuntimeContext::new();             // with the format crates registered, as above
let shown = open(&ctx, "anim.gif")?;                        // full canvases
let file = open_with(&ctx, "anim.gif", &OpenOptions::new().with_layers(true))?;
println!("{:?} canvas, {:?} plays", file.canvas_size(), file.loop_count());
for f in &file {
    println!("{} {:?} {:?} {:?}", f.page(), f.delay(), f.dispose(), f.blend());
}

let seq: LayerSequence = file.layers()?;                   // or LayerSequence::open(&ctx, path, &opts)
let coalesced = seq.coalesce()?;                           // every frame a full canvas
let small = coalesced.optimize(&OptimizeOptions::new().with_transparency(true))?;
let still = seq.with_background_rgba8([255, 255, 255, 255]).flatten()?;
small.save(&ctx, "small.gif", &SaveOptions::default())?;   // layers, where the format's encoder takes them
```

Layers are read from and written to GIF, APNG and animated WebP
(`oxideav-gif` after 0.0.17, `oxideav-png` after 0.1.16, `oxideav-webp`
after 0.4.0). `opens_layers(&ctx, "gif")` and
`encodes_layers(&ctx, "gif", &opts)` tell whether the registered crate
does; with a decoder that does not, `with_layers(true)` opens the
composited frames, and with an encoder that does not, a layered list is
written as full canvases — the file plays the same either way.

`loop_count()` is the number of plays (`0` = forever) for every format,
with any registered `oxideav-gif`; `SaveOptions::with_loop_count(plays)`
writes it. `ImageFile::background()` is the colour the file states;
`canvas_background()` is the one its canvas is composited on (none for
PNG, whose `bKGD` does not fill an APNG canvas).

`oxideav_image::layers` has the operations on a plain `&[Image]`
— coalesce, the optimisers (exact, frame, plus, transparency),
deconstruct / compare, flatten / mosaic / merge, trim, composite of two
lists, duplicate and zero-delay removal, page and delay edits — at
8-bit, 16-bit and float depth. The rules, the per-format table, the
measurements and the record layers travel in are in the
[engineering notes](ENGINEERING.md#layers).

## Hardware codecs

When the registry holds several implementations of a codec — the
pure-Rust one and a hardware bridge — the gateway uses a software one
and turns to hardware only when no software implementation takes the
stream. `OpenOptions::with_hardware` / `SaveOptions::with_hardware`
change that:

```rust
use oxideav_image::{HardwarePolicy, OpenOptions};

let opts = OpenOptions::new().with_hardware(HardwarePolicy::HardwareFirst);
```

`SoftwareFirst` is the default; `SoftwareOnly` and `HardwareOnly` never
construct the other class. An implementation that refuses the stream
before producing a picture gives way to the next one, which starts over
on the same input; `HardwarePolicy` documents the order and the error
reported when every candidate fails.

## Limits

`OpenOptions::max_pixels` is a budget over the decoded pixels of the
whole file: checked from the stream geometry before a decoder exists
and again before each picture is kept, so an oversized file fails with
`LimitExceeded` before its pixels are decoded. `max_frames` bounds what
the budget has to cover. `decode_bytes(&[u8])` copies the slice once
(the demuxer needs an owned seekable reader); `decode_vec` does not.

`OpenOptions::allow_containers` / `deny_containers` (`Option<Vec>` =
any when `None`; `Vec`, deny wins; names compare case-insensitively)
are checked on the probe result before the demuxer parses the header;
`allow_codecs` / `deny_codecs` are checked on the demuxer's stream table
— every video stream's codec id — before any decoder is created. A
refused file costs one probe (containers) or one header parse (codecs)
and fails with `Restricted`; streams the gateway never decodes (audio,
data) are not checked. `oxideav-io` enforces the same lists ahead of
the gateway today; the gateway now offers them so io can hand its lists
through (`OpenOptions::with_allow_containers(..)` and friends) instead
of parsing the header itself.

## Errors

| Variant | When |
|---|---|
| `Io` | File or stream I/O failed. |
| `UnknownFormat` | No container probed the input, the name / extension matches nothing with a muxer, or the extension belongs to a codec-only crate with no demuxer. |
| `NoImage` | A container matched but holds no video stream whose codec has a registered decoder, or decoded no picture without any decoder failing. |
| `Unsupported` | No encoder for the codec, no layout of the ladder accepted, mixed geometries into a one-geometry container or a codec-only format, a picture whose converted shape differs from its output stream's, a planar layout asked for as packed bytes, a `crop` origin off the chroma grid or on a bit-packed layout. |
| `InvalidData` | Caller data inconsistent with its geometry (buffer length, plane count, stride, a plane too small for the stated size), a crop window outside the picture, a stream without a pixel format whose decoder reports none, a decoded picture that does not match the shape its decoder reports (a shape change with neither event nor generation bump). |
| `LimitExceeded` | `max_pixels` would be exceeded. |
| `Restricted` | The probed container or a video stream's codec is refused by the allow / deny lists; nothing was decoded. |
| `Core` | A registry, demuxer, decoder, muxer or encoder error, unchanged. When a codec has several registered implementations and all of them fail, the error of a software one, a data error (`InvalidData`) ahead of a refusal (see `HardwarePolicy`). |

### What the gateway deliberately does not do

- **Format-specific depth.** HEIF item graphs, PNG chunks, TIFF pages
  by tag, EXR channels and the like stay under the format crates' own
  names (`oxideav_heif::HeifFile`, `oxideav_png::PngMetadata`, …). The
  gateway is the common floor.
- **Parsing metadata.** ICC / Exif / XMP / IPTC are carried as opaque
  blobs (see *Metadata*) and routed by kind; the gateway never reads
  inside them (orientation, colour management and tag readers are the
  consumer's). `ImageFile::metadata()` is the container's string pairs
  as the demuxer reports them.
- **Guessing.** A stream without a declared pixel format whose decoder
  reports none either, a frame whose plane count or plane sizes
  disagree with the label, or a probe miss is an error, not an
  inference. A picture's shape comes from the stream parameters the
  decoder's event or generation keeps current, never from its planes.

## License

MIT — Copyright (c) 2026 Karpelès Lab Inc.
