# oxideav-image engineering notes

[Back to usage and installation](README.md)

[API](#api) · [Format resolution](#format-resolution) · [Metadata](#metadata) · [Geometry](#geometry) · [Layers](#layers) · [Testing](#testing)

## API

| Item | Role |
|---|---|
| `open(&ctx, path)` / `open_with(.., &OpenOptions)` | Probe the file (extension as hint), open its demuxer, decode every video stream → `ImageFile`. |
| `decode_bytes(&ctx, &[u8])` / `decode_vec(&ctx, Vec<u8>)` / `decode_reader(&ctx, Box<dyn ReadSeek>, &OpenOptions)` | Same from memory (`decode_vec` without a copy) or any seekable reader. `*_with` variants take `OpenOptions`. |
| `ImageFile` | `container()`, `metadata()`, `loop_count()` (plays, `0` = forever), `canvas_size()`, `background()`, `canvas_background()`, `layers()` (see *Layers*), `primary()`, `frames()`, `frames_mut()`, `iter()`, `into_frames()`, `into_primary()`, `len()`; `IntoIterator` for `ImageFile` and `&ImageFile`. Metadata: `blobs()`, `stream_blobs(i)`, `blob(&kind)`, `icc()`, `exif()`, `xmp()`, `iptc()`, `has_metadata()`, `retain_blobs(f)`, `strip_metadata()` (see *Metadata*). |
| `Image` | A `VideoFrame` + `CodecParameters`: `width` / `height` / `format` / `color_signal` / `palette`; `palette_alpha`, `palette_rgba(i)`, `palette_entries`, `has_palette_alpha`, `has_alpha` (see *Palette alpha*), `is_opaque` / `has_transparency` (the alpha samples, see *Pixel-format ladder*); `delay`, `timestamp`, `stream`, `index`, `raw_timing`, `time_base`; `to_format(PixelFormat)`, `to_gray8`, `to_rgb8`, `to_rgba8`, `to_gray16`, `to_rgb16`, `to_rgba16`, `to_packed`, `as_packed`, `into_raw`, `crop`, `with_delay`, `with_color_signal`, `with_palette_rgba` / `with_palette` / `with_palette_alpha`, `frame`, `params`, `into_video_frame`. Layer record (see *Layers*): `page` / `set_page` / `with_page` / `with_offset` / `offset` / `canvas_size` / `is_full_canvas`, `dispose` / `with_dispose`, `blend` / `with_blend`, `ticks_per_second` / `delay_ticks` / `with_delay_ticks`. Container string metadata (see *Metadata*): `container_metadata` / `container_metadata_value(key)` / `set_container_metadata` / `with_container_metadata`, `loop_count` / `with_loop_count` / `set_loop_count`. Metadata: `frame_blobs`, `stream_blobs`, `blobs`, `blob(&kind)`, `blobs_of(&kind)`, `icc`, `exif`, `xmp`, `iptc`, `has_metadata`, `with_blob(s)` / `set_blobs` / `push_blob` / `with_stream_blobs` / `take_blobs` / `retain_blobs` / `strip_metadata` / `without_metadata`. |
| `Image::from_rgb8` / `from_rgba8` / `from_indexed` / `from_raw` / `from_planes` / `from_video_frame` | Fallible constructors: geometry, plane count, stride and length are validated; `from_indexed` takes RGBA palette entries. |
| `encode(&ctx, &Image, "png", &SaveOptions)` / `encode_frames(&ctx, &[Image], ..)` / `save(&ctx, &Image, path, ..)` | Encoder + muxer by container name or extension; see *Format resolution*, *Pixel-format ladder* and *Geometry*. |
| `encode_detailed(&ctx, &[Image], format, ..)` / `save_detailed(&ctx, &[Image], path, ..)` → `Encoded` | The same encode with its report: `bytes()` / `into_bytes()`, `pixel_format()` (the layout the encoder was handed), `metadata_written()` / `metadata_dropped()` / `metadata_complete()` (the container string-metadata keys the target stored / had no field for; see *Metadata*). |
| `encoder_options(&ctx, format, &SaveOptions)` | The option schema of the encoder `encode` would use (names for `SaveOptions::with_option`). |
| `support(&ctx, format)` → `FormatSupport` / `can_open(&ctx, format)` / `codec_only_formats(&ctx, names)` | The registry's answer for a name or extension without touching a file: `container()`, `has_demuxer()` / `has_muxer()` / `has_decoder()` / `has_encoder()`, `can_open()` / `can_save()`, `is_codec_only()` / `is_unknown()`. |
| `can_encode(&ctx, format)` / `resolve_target(&ctx, format, &SaveOptions)` | "Will this save?" before decoding: `can_encode` is a yes / no; `resolve_target` returns the `EncodeTarget` (`format()`, `container()` / `is_codec_only()`, `codec()`, `accepted_pixel_formats()`, `options()`, `ladder(src, &opts)` / `ladder_for(&image, &opts)`, `metadata_support()`, `metadata_keys_dropped(&ctx, keys)`) or the error `encode` would return before looking at a picture. |
| `OpenOptions` | `execution` (`with_execution_context(ctx)` / `with_threads(n)` / `serial()`, see *Execution budget*), `max_frames`, `ext_hint`, `decoder_options`, `max_pixels`, `allow_containers` / `deny_containers` / `allow_codecs` / `deny_codecs`, `strip_metadata` / `strip_blobs` (`without_metadata()`, `with_stripped_blobs(kinds)`), `pixel_format` (`with_pixel_format(f)`: convert every picture after decoding; default keeps the decoder's layout), `layers` (`with_layers(true)`: an animation as its stored layers instead of composited canvases; see *Layers*). |
| `SaveOptions` | `execution` (`with_execution_context(ctx)` / `with_threads(n)` / `serial()`), `loop_count` (`with_loop_count(plays)`, see *Layers*), `quality`, `pixel_format`, `codec`, `options`, `time_base`, `default_delay`, `blobs` (`with_blob(s)`), `strip_metadata` / `strip_blobs` (`without_metadata()`, `with_stripped_blobs(kinds)`), `container_metadata` (`with_container_metadata(pairs)` / `with_container_metadata_entry(k, v)`), `strip_metadata_keys` (`with_stripped_metadata_keys(keys)`), `strict_metadata` (`with_strict_metadata(true)`). |
| `Page` / `Dispose` / `Blend` | The per-frame layer record (`#[non_exhaustive]`; `Page::new(w, h).with_offset(x, y)`). |
| `layers::*` | Format-independent layer operations: `coalesce`, `apply_disposal`, `compare_any` / `deconstruct`, `compare_clear`, `compare_overlay`, `optimize`, `optimize_frame`, `optimize_plus`, `optimize_transparency`, `remove_dups`, `remove_zero`, `flatten`, `mosaic`, `merge`, `trim_bounds`, `composite_layers`; the exact optimiser `optimize_layers` (`OptimizeOptions`); list edits `append`, `reset_page`, `repage`, `set_canvas`, `translate`, `trim`, `trim_to`, `clip_to_canvas`, `set_delay`, `set_delay_ticks`, `scale_delays`, `total_delay`, `set_loop_count`, `select`, `reverse`; `LayerSequence` (frames + canvas, background, loop count); `_with` variants take `LayerOptions` (background, `BackgroundRule`, thread budget); `layers(frames, LayerMethod, &opts)` dispatches. See *Layers*. |
| `LayerRecord`, `opens_layers`, `encodes_layers`, `Encoded::layered`, `BACKGROUND_COLOR_KEY` | How layers travel through the registry: the decoder option `layers`, the per-frame `image-layer` record and the `background_color` metadata key. See *Layers*, *Through the registry*. |
| `BlobKind` / `MetadataBlob` / `MetadataSupport` | The framework's blob types, re-exported; `MetadataSupport` is what `EncodeTarget::metadata_support()` answers. |
| `ImageError` (`Error`) | `#[non_exhaustive]`: see *Errors*. |

All conversions go through `oxideav-pixfmt`; `to_gray8` / `to_rgb8` /
`to_rgba8` / `to_gray16` / `to_rgb16` / `to_rgba16` return rows without
padding. The colour signal used for YCbCr ↔ RGB is the frame's own
record, else the stream-level one from the container, else pixfmt's
defaults.

**16-bit views (`to_gray16` / `to_rgb16` / `to_rgba16`)** are the
lossless path for texture consumers. The depth rule: a 16-bit source is
returned exactly (its samples are never requantised, whatever the
layout hop — grey ↔ RGB ↔ RGBA at 16 bits stage only through 16-bit
pivots, never through an 8-bit one); an 8-bit sample `s` widens to
`s × 257` (`0 → 0`, `255 → 65535`, every value exactly representable
back); 10- / 12-bit samples scale to the 16-bit full range the same
way; deep YCbCr goes through the colour matrix at 16-bit precision.
Grey of a colour source is pixfmt's grey derivation (the rounded mean
of R, G, B) at the view's depth. Alpha is opaque (`65535`) when the
source has none.

### Format resolution

- **Opening:** the registry's probe (magic bytes, extension hint as a
  tie-breaker) picks the container; every video stream gets a decoder
  chosen among the registered implementations of its codec (next
  point); other streams are skipped. Pictures come
  back in packet order; `Image::stream()` says which stream each came
  from (a HEIF with a primary item and a sequence track yields the
  still from stream 0 and the track's frames from stream 1). **The
  decoder's word wins:** frames carry no format fields, so a picture
  is described by its stream's parameters with the decoder's report
  (`Decoder::output_params()`: layout, emitted size, colour signal —
  a hardware decoder's negotiated layout, a codec that reads its
  configuration record) merged over the container's. The report is
  read before the first picture and again only when the decoder's
  `output_params_generation()` moves (an `OutputParamsWatch` per
  stream), so a mid-stream change relabels the pictures from that one
  on. The gateway never reports a layout the decoder did not emit, and
  a stream with no label opens when its decoder knows the layout. The
  merged parameters are shared by the stream's pictures of one shape
  (`Image::params()` says what the picture is).
- **Which implementation** (`HardwarePolicy`, on
  `OpenOptions::hardware` and `SaveOptions::hardware`): a codec id can
  have several implementations in the registry, a software one and
  hardware bridges, in registration order. The gateway tries them
  class first (software by default; `HardwareFirst` reverses it,
  `SoftwareOnly` / `HardwareOnly` exclude the other class), then by
  ascending `CodecCapabilities::priority`, then by registration order,
  an implementation whose declared limits do not take the stream last.
  A candidate that fails before it has produced anything — its factory
  refuses, or a packet, a picture request or the flush errors while no
  picture has come out — is dropped and the next one starts over on
  the same packets (kept, not copied, while a restart is possible: up
  to 64 packets, and none at all for a codec with one implementation);
  what the dropped decoder reported about its output is forgotten.
  After its first picture a decoder is never swapped. Encoders follow
  the same rule per geometry group, "produced" meaning a packet; the
  target description (`resolve_target`: accepted layouts, option
  schema, layer support) and the layout ladder are those of the
  candidate tried first, and the gateway's own knobs (`quality`,
  `threads`, `loop_count`) are set per candidate from its own schema.
  **When all fail** the error is a candidate's own (`ImageError::Core`,
  unchanged): a software candidate's when one was tried, among those
  one that describes the data (`InvalidData`) over any other and any
  other over a refusal (`Unsupported`, not found), the earliest tried
  on a tie — so the verdict on a file does not depend on the host's
  bridges. A stream whose codec has no registered decoder is skipped,
  as before; one whose every candidate refuses is that error when its
  packets come ahead of the file's first picture (a later stream is
  not promoted to primary) or when the file yields no picture, and is
  skipped behind a decoded picture. Nothing in the gateway probes a
  format by decoding it: "does this format apply" is the registry's
  container probe (`UnknownFormat`), answered before any decoder
  exists, so a decoder error always means "this is that format, and
  it did not decode".
- **Mid-stream shape changes** (core 0.1.43 `Frame::StreamParams`): a
  decoder whose size or layout changes returns the event just before
  the first picture of the new shape; the gateway folds it into the
  stream's parameters (`OutputParamsWatch::observe_frame`), so every
  picture after it carries its own shape. A decoder that only bumps
  its generation is followed the same way; the two agree, so each
  change is merged once. The event is never a picture: it takes no
  index, no packet timing, no `max_frames` slot and no pixel budget
  (each picture is charged its own size), on every decode path —
  pictures as they come, and those drained after `flush`. A decoder
  that changes shape without either signal is caught when a picture's
  planes are too small for the shape it would be labelled with
  (`InvalidData` naming the picture) — never handed out mislabelled.
- **Saving:** the format name or extension resolves to a container with
  a muxer. The payload codec is the container's default: the codec of
  the same name (png, bmp, tiff, heif, …) or the few that differ (`jpeg`
  → `mjpeg`, `dcx` → `pcx`, `ani` / `cur` → `ico`, `svgz` → `svg`,
  `iff_*` → `ilbm`); `SaveOptions::codec` overrides it (`"hevc"` or
  `"av1"` for a HEIF sequence track, for instance). **Ruling (round
  476):** the requested format name picks the codec when an encoder of
  that name exists on the resolved container — a muxer serving several
  brands through several extensions (`heic` / `avif` / `heif` on the
  heif muxer) receives the brand asked for: `encode(img, "avif", ..)`
  uses codec `avif`, `"heic"` / `"heif"` the container's default
  `heif`; `EncodeTarget::codec()` reports the chosen id. No encoder of
  the requested name → the table above, then the container's own name.
- **Asking first:** `can_encode(&ctx, "webp")` says whether a name or
  extension resolves to something writable at all; `resolve_target`
  tells which container and encoder, the layouts the encoder declares
  and the ladder a given source layout would walk — so a converter can
  refuse a target before decoding a large source, and a renderer can
  pick the output layout it will produce. Neither touches pixels.
- **Codec-only formats** are a registry question, not a list:
  `support(&ctx, name)` says whether a name or extension resolves to a
  container (demuxer / muxer registered) or to a codec standing alone
  (`FormatSupport::is_codec_only`), `can_open` / `can_encode` answer
  the two directions, and `codec_only_formats(&ctx, names)` filters a
  list. For a codec registered without any container `encode` / `save`
  write the encoder's single packet as the file (prefixed encoder
  variants resolve too: `webp` → `webp_vp8l`, or `webp_vp8` when a
  quality is asked) and `open` answers `UnknownFormat` naming the
  codec. **Survey (round 478, `oxideav list` on the umbrella registry):
  none of the 25 image crates is codec-only any more** — every one
  registers a demuxer and a muxer (gif since 0.0.14; `avif` is a codec
  on the `heif` container; `ani`, `mjpeg-raw` and the `iff_acbm` /
  `iff_tvpp` brands are demux-only, which is a different thing). The
  umbrella's gateway test re-surveys with `support` rather than
  trusting this sentence.

### Pixel-format ladder

`encode` hands the encoder the picture's own layout first and, when the
encoder or the muxer refuses it, steps through other layouts pixfmt
can reach from it. The order is a rule, not a table:

1. **colour-model distance** — the source's own model (RGB or YCbCr);
   then the other additive model; then CMYK (a four-ink layout for a
   three-channel picture is a last resort, never a tie-breaker on
   channel count: it is offered only when the source *is* CMYK or
   nothing closer is accepted); a palette rung (`Pal8`, a quantisation)
   after CMYK; grey **last** — only when the source is grey (then it
   comes first, followed by RGB, which is exact for grey, then YCbCr,
   then CMYK) or when nothing colour was accepted;
2. within a model, the source's precision tier first, then the wider
   tiers closest first (a widening is exact), then the narrower ones
   closest first — the tiers are the 15-bit words (`Rgb555*` /
   `Bgr555*`), the 16-bit words (`Rgb565*` / `Bgr565*`), eight bits a
   sample (the padded `Rgbx` / `Bgrx` / `Xrgb` / `Xbgr` included) and
   deeper: a 24-bit picture reaches a 48-bit layout before a 16-bit
   word, a `Rgb565` picture an 8-bit layout before a `Rgb555` one;
3. **transparency** as the pixels have it: a source with something
   transparent (an alpha sample below full, or a palette entry that is
   not opaque — `Image::has_transparency`) keeps alpha-carrying rungs
   ahead; a source in an alpha layout whose alpha is all full
   (`Image::is_opaque`) is offered the opaque layout of its model,
   tier, chroma fidelity and packing *before itself* (an opaque `Rgba`
   picture saves as `Rgb24`, an opaque `Yuva420P` as `Yuv420P`), then
   its own layout, then the rest; a source without alpha is never
   offered an alpha rung ahead of an opaque one;
4. YCbCr rungs at or below the source by decreasing chroma fidelity,
   then above it, closest first (a 4:2:0 source offers 4:2:2 before
   4:4:4);
5. packed before planar (`Rgb24` before `Gbrp8`).

An encoder that declares its accepted layouts
(`CodecCapabilities::accepted_pixel_formats`) is offered exactly those,
sorted by the same rule (the source itself only when it is declared).
One that declares nothing — a video codec taking 4:2:0 / 4:4:4 / 4:0:0,
say — gets the fixed rungs `Rgba`, `Rgb24`, `Rgba64Le`, `Rgb48Le`,
`Yuva444P`, `Yuva420P`, `Yuv444P`, `Yuv422P`, `Yuv420P`, `Yuv444P10Le`,
`Yuv420P10Le`, `Yuv444P16Le`, `Ya8`, `Gray8`, `Gray16Le`, sorted the same
way (no CMYK, no palette); an RGB picture therefore reaches such an
encoder as 4:4:4 YCbCr, never as grey. `SaveOptions::pixel_format`
replaces the ladder by a single layout. When every rung fails for the
same reason (an unknown option, a muxer refusing the stream) that
error is returned unchanged; otherwise `Unsupported` lists what each
rung hit.

`EncodeTarget::ladder(src, &opts)` is the rule applied to a layout
alone (transparency read from the layout); `ladder_for(&image, &opts)`
applies it to a picture, alpha samples and palette record read.

**Ruling (round 478).** An `Rgba` source saved as JPEG arrived as a
four-component CMYK JPEG: `Cmyk` and `Rgb24` tied as "RGB family, no
alpha" and sorted by name. Colour-model distance now decides before
anything else, an alpha source whose alpha is all `255` prefers the
opaque three-channel layout of its model, and CMYK is offered only
after every additive layout — pinned against a JPEG-like declared set
(full-range and studio YCbCr, grey 8 / 16, RGB, planar GBR, CMYK) in
the unit tests.

### Native layouts

The gateway never converts on its own. A picture opens in the layout
its decoder emitted — YCbCr, CMYK, an indexed palette, or one of the
packed RGB labels of core 0.1.41 (the 16-bit `Rgb555Le` / `Rgb555Be` /
`Bgr555Le` / `Bgr555Be` / `Rgb565Le` / `Rgb565Be` / `Bgr565Le` /
`Bgr565Be` words and the padded 32-bit `Rgbx` / `Bgrx` / `Xrgb` /
`Xbgr` orders) — and stays in it unless the caller asks:
`OpenOptions::with_pixel_format(f)` converts every picture once after
decoding, `to_format` / `to_*8` / `to_*16` convert on demand. Every
single-plane layout with whole bytes per pixel is a raw layout
(`from_raw`, `as_packed`, `to_packed`, `crop`); padding is not alpha
(`has_alpha()` is false, `is_opaque()` true).

Saving: an encoder that declares a picture's layout receives it as is
(`Encoded::pixel_format()` says which layout went in); one that does
not gets the ladder's best rung pixfmt reaches. The packed RGB labels
are newer than some `oxideav-pixfmt` releases: the gateway asks pixfmt
whether it describes such a layout (a direct step to or from `Rgba`)
before planning any conversion through it, so with a release that
predates them a word picture still opens, crops, re-encodes natively
and is handed out raw, while a conversion is `Unsupported` (an encode
whose encoder declares no reachable layout says so) instead of a fault
inside pixfmt.

### Options

`SaveOptions::quality` is forwarded as the encoder's `"quality"` option
only when the encoder's declared schema has one (encoders parse their
options strictly; a lossless encoder would reject the unknown name).
`SaveOptions::with_option(name, value)` is forwarded verbatim; names
come from `encoder_options`. `OpenOptions::with_decoder_option` does the
same on the decoding side.

### Execution budget

Every decoder and encoder the gateway creates is handed an
`oxideav_core::ExecutionContext` through `set_execution_context`
(before its first packet or frame — the framework's threading
contract), so budgeted codecs (HEIF / AVIF / AV1 / H.265 tile- and
slice-parallel decodes) parallelise through the gateway. The budget
is `OpenOptions::execution` / `SaveOptions::execution`: `None` — the
default — is the host's parallelism (`ExecutionContext::auto()`,
`std::thread::available_parallelism`; a caller-set `threads` decoder /
encoder option counts as the budget when no explicit one is given, so
a codec reading both channels hears one number), `with_threads(n)`
caps it,
`serial()` pins the codec to one worker, `with_execution_context(ctx)`
hands one through; `execution_context()` tells what the codecs will
get. Where a codec's declared option schema has a `threads` option the
caller did not set, the same budget is forwarded through that option
as well, so a codec that reads its budget from an option rather than
the context still gets it; a caller-set `threads` option wins on that
channel. A codec with no internal parallelism ignores the budget, as
the contract allows.

Measured (round 478, gateway `open`, best of 3, 18-logical-core host)
on the two iPhone HEICs under `docs/image/heif/device-samples`: the
12 MP `iphone_13_pro_max.HEIC` (48 HEVC tiles) opens in 0.481 s serial,
0.271 s at 2 workers, 0.174 s at 4, 0.103 s at 8 and 0.077 s at the
host default; the 8.5 MP `IMG_5195.HEIC` (42 tiles) in 0.274 / 0.146 /
0.086 / 0.050 / 0.036 s. Before round 478 the gateway set no budget, so
every open ran serial.

### Metadata

Opaque payloads — ICC profiles, Exif, XMP, IPTC, anything a format
embeds as bytes it does not interpret — are framework `MetadataBlob`s
(`oxideav_core::blob`, core 0.1.40: a `BlobKind` name, an optional
media type and the bytes, with a format-neutral payload convention per
well-known kind so a blob lifted from one format drops into another).
They ride at two levels:

- **stream level** — `CodecParameters::blobs`, as the demuxer declared
  them for the stream: the file's profile, its Exif, its XMP.
  `ImageFile::blobs()` / `icc()` / `exif()` / `xmp()` / `iptc()` /
  `blob(&kind)` read the primary picture's stream; `stream_blobs(i)` any
  stream.
- **per picture** — the frame's blobs record (`VideoFrame::blobs`),
  lifted into `Image::frame_blobs()` when the picture is built: a
  multi-page TIFF's per-page Exif, a HEIF burst item's own profile.

**Precedence (ruling):** `Image::blobs()` / `blob(&kind)` /
`blobs_of(&kind)` / `icc()` and friends return the frame's blobs first,
then the stream blobs of kinds the frame does not carry — a frame blob
overrides every stream blob of the same kind. `Image::frame()` hands
back the frame without its blobs record; `into_video_frame` re-attaches
it, so a pipeline receives exactly what the decoder produced.

**Opening:** `OpenOptions::without_metadata()` (`strip_metadata`) drops
every blob at both levels before the decoder, the pictures or a later
`encode` see them; `with_stripped_blobs([BlobKind::EXIF])` drops kinds.
`ImageFile::retain_blobs(f)` / `strip_metadata()` do the same to an
open file. The container's string metadata (`ImageFile::metadata()`) is
not a blob and is never stripped. The pictures of a stream share its
parameters (copy on write), so a long animation or a many-page document
holds the stream's profile once.

**Saving:** `encode` / `encode_frames` hand blobs to the encoder at both
levels. The encoder's `CodecParameters::blobs` get the first picture's
stream blobs — and, for a single-picture encode, its frame blobs ahead
of them (a still-format encoder reads the stream parameters, and the
picture's own metadata is the file's) — and every frame carries its own
frame blobs on its record. `SaveOptions::with_blob(b)` writes `b` at the
stream level and replaces every source blob of its kind **at both
levels** — the stream's and every picture's frame record (set a
profile, swap the XMP packet): a blob set on the options is the one
that gets written, period, so a reopen cannot let a same-kind frame
blob override it (ruling, round 478; until then only the stream level
was replaced). `without_metadata()` / `with_stripped_blobs(kinds)`
withhold the source's. Whether the format embeds a kind is the
encoder's business: `EncodeTarget::metadata_support()` is
`MetadataSupport::PassThrough` for every target today — the framework
has no per-kind encoder declaration (`Declared(kinds)` is reserved for
one) — and the *Survey* below says what each crate carries.

**Container string metadata** (`title`, `comment`, `copyright`,
`copyright:<lang>`, a format's own keys — the pairs `Demuxer::metadata`
reports and `ImageFile::metadata()` returns) is not a blob. Every
opened picture carries its file's pairs (`Image::container_metadata()`,
one shared copy), so an encode writes them back without the file being
threaded through: the first picture's pairs, minus
`SaveOptions::strip_metadata_keys` (all of them under
`without_metadata()`), with `SaveOptions::container_metadata` on top —
a pair there replaces every source pair under its key — go to the
target's muxer through `Muxer::set_metadata` (core 0.1.41) before its
header. What the target cannot hold is **reported, never silently
lost**: `encode_detailed` / `save_detailed` return `Encoded`, whose
`metadata_written()` lists the keys the muxer stores
(`Muxer::carries_metadata_key`) and `metadata_dropped()` the keys it
has no field for — every key for a muxer without text (the default
`set_metadata` answers `Unsupported`) and for a codec-only format (no
muxer at all). `SaveOptions::with_strict_metadata(true)` turns a
dropped key into an `Unsupported` error naming it. A muxer refusing
the pairs for another reason (a value its field cannot hold) fails the
encode with its error — no other layout of the ladder is tried for
that. So open → save → open keeps every key the target carries, and
the report names the rest. Before decoding anything,
`resolve_target(..)?.metadata_keys_dropped(&ctx, &keys)` gives the same
answer (the muxer opened on a scratch sink with a probe stream and
asked; `None` when no probe stream opens it).

The `loop_count` pair is not text: it is the animation's play count
(`ImageFile::loop_count()`, normalised to plays), carried by every
picture as `Image::loop_count()`. A multi-picture encode with no
`SaveOptions::loop_count` writes the first picture's count in the
target's unit (see *Layers*); a single picture is a still and writes
none.

### Palette alpha

An indexed (`Pal8`) picture carries its colours in the frame's palette
record and, since core 0.1.40, their transparency in a palette-alpha
record beside it (one byte per entry, possibly shorter than the
palette; uncovered entries are opaque): GIF's transparent index, PNG
`tRNS` on colour type 3, TGA 32-bit colour maps. The gateway honours it:

- `Image::palette_alpha()`, `palette_rgba(i)` (alpha `255` when absent),
  `palette_entries()`; `has_palette_alpha()` is true when any entry is
  not `255`, and `has_alpha()` is true for an alpha layout or such a
  palette.
- `to_rgba8` / `to_rgba16` — and any alpha layout through `to_format` —
  expand the picture through `palette_rgba`: a transparent entry yields
  alpha `0`, opaque and uncovered ones `255`; an index past the palette
  is opaque black (as pixfmt expands it).
- `to_rgb8` / `to_rgb16` / `to_gray8` / `to_gray16` **drop** the alpha
  (ruling): the entry's stored RGB, never composited over anything.
- The ladder ranks the alpha-carrying rungs first for a palette with a
  non-opaque entry (`Rgba` before `Rgb24`, `Yuva444P` before `Yuv444P`),
  so an RGB-only encoder receives the transparency rather than a
  flattened picture; `EncodeTarget::ladder_for(&image, &opts)` previews
  what `encode` tries (`ladder(PixelFormat, ..)` reads the layout alone,
  and `Pal8` has no alpha of its own).
- `crop` keeps both records; `from_indexed(w, h, indices, &[[r, g, b,
  a]])` builds one, attaching the alpha record only when an entry is
  not opaque (no record means opaque).

### Geometry

`encode_frames` never resizes. Pictures of one size share an output
stream; every distinct size, in first-appearance order, is a further
video stream of its own — the shape ICO entries and EXR parts take
through the framework. A container whose muxer takes several streams
(ico, exr) writes the set; one whose muxer takes a single geometry
refuses it, and the gateway reports that as `Unsupported` naming the
geometries (`"container 'png' refused 2 picture geometries (16x16,
32x32): …"`). A codec-only format (one packet, no muxer) refuses mixed
geometries before anything is encoded. `Image::stream()` on the decoded
side tells which stream each picture came from.

**Shape changes on the encode side.** No encoder ever sees its input
shape change mid-stream, and the gateway never sends a
`Frame::StreamParams` event to one: the layout is one per encode (the
ladder rung for the first picture's layout, any picture's transparency
counted) and every picture is converted to it; a change of size is a
further stream as above, or the typed refusal. A picture whose
converted shape still differs from its stream's is refused as
`Unsupported` before it reaches the encoder. A sequence opened from a
decoder that changed shape mid-stream therefore saves to a
multi-geometry container one stream per size, and is refused by a
one-geometry one.

A *layered* list — more than one picture, some of them sub-rectangles of
their canvas (a page offset or a canvas larger than the picture) or
disposing their rectangle (`Dispose::Background` / `Previous`) — is
one animation, not a set of geometries. An encoder that declares the
layer record (*Layers*, *Through the registry*) is handed the frames
as layers, each with its rectangle, disposal and blending; for any
other encoder `encode_frames` coalesces the list and writes every frame
as its full canvas. Either way the file plays exactly as the list
displays.

### Timing

Delays are read from the stream, never from a format table:

- `Image::delay()` is the packet's `duration` in the stream time base
  when the demuxer set one; else the gap to the next picture of the
  same stream; the last picture without a duration repeats the previous
  delay. A zero duration is a real zero (GIF89a §23.c.vii Delay Time 0,
  APNG `delay_num` 0 — the intermediate frames optimisers add) when
  the timestamps agree with it (the next picture starts at the same
  tick, or there is none); a zero contradicted by a later timestamp
  yields to the gap. A stream with a single picture is a still and has no delay,
  whatever nominal duration its demuxer stamped. A stream on a `1/1`
  time base is untimed by convention (HEIF bursts, EXR parts, ICER
  bands, TIFF pages): its pictures are indexed, not scheduled, and
  report no delay. `Image::timestamp()` is the presentation time from
  the stream start.
- `encode_frames` rescales every picture's delay (or
  `SaveOptions::default_delay`, 100 ms) to `SaveOptions::time_base`
  (milliseconds by default; 1/100 s for `png`, the APNG delay unit),
  gives frames cumulative `pts`, and — when the encoder returns one
  packet per picture — stamps `pts` / `dts` / `duration` / `time_base`
  on the packets so `decode(encode_frames(..))` reports the same
  delays. An encoder that folds every picture into one packet (png
  writes an APNG itself) is re-run once per picture when the container
  has a muxer, so the muxer assembles the file with these delays. A
  single still is written without a duration.

### Layers

Every picture carries a layer record, the model the animated formats
share (GIF89a §18 / §20 / §23, PNG 3rd edition §11.3.6 `acTL` /
`fcTL`, RFC 9649 §2.7.1 `ANIM` / `ANMF`, JPEG XL 18181-1 Annex F frame
header):

| Field | Meaning | Default |
|---|---|---|
| `page()` → `Page { width, height, x, y }` | The animation's virtual canvas and the picture's top-left corner on it (offsets may be negative; outside parts clip). `canvas_size()` is the page size, or the picture's own for a side left at `0`. | `0×0+0+0` — the picture is its own canvas |
| `dispose()` → `Dispose` | `Unspecified` / `None` / `Background` / `Previous`: what happens to the rectangle once the delay is over (GIF codes 0–3: `Dispose::from_gif_code`). `Previous` on the first frame restores the initial canvas, i.e. the background (the APNG rule). | `Unspecified` (acts as `None`) |
| `blend()` → `Blend` | `Over` (non-premultiplied OVER, RFC 9649 §2.7.1.1) or `Source` (replace the rectangle, alpha included). | `Over`; decoded pictures are `Source` (see below) |
| `delay()`, `delay_ticks()` at `ticks_per_second()` | The delay, and the same in ticks: the rate set by `with_delay_ticks(t, tps)`, else the stream time base when it is a whole number of ticks per second (GIF 100, WebP 1000), else 100. | — |
| `ImageFile::loop_count()` | Plays, `0` = forever — the demuxer's `loop_count` pair, which counts plays in every format crate: APNG `num_plays`, WebP Loop Count, JPEG XL `num_loops` as stored; a GIF's NETSCAPE2.0 field counts the repeats after the first pass and is reported as `n + 1`. `None` when the file states none (such a GIF plays once). | — |

`SaveOptions::with_loop_count(plays)` writes it back as the
`loop_count` option of the encoder (when its schema declares one) and
of the muxer's stream, in the unit of that option: plays, except for a
GIF, whose option is the file's own field (`plays − 1`; one play = `-1`,
no looping block; `0` = forever).

**Which `oxideav-gif`.** The gateway never links a format crate, so it
meets whatever version the application registered. Up to 0.0.17
`oxideav-gif` reported the NETSCAPE2.0 field raw under `loop_count`
(repeats); after it, plays. The two are told apart in the registry:
the release that changed the pair is the one whose decoder declares the
`layers` option. For a `gif` file with a finite count the gateway asks
whether a registered decoder of the stream's codec declares it — yes:
the pair is plays; no: the pair is repeats and gets the `+ 1`. So
`ImageFile::loop_count()` is plays with either (the raw pair is still
what `ImageFile::metadata()` shows). On the way out the gateway uses
the `loop_count` *option*, not the muxer's `loop_count` metadata pair,
because the option kept one meaning across those versions; the pair is
never handed to `Muxer::set_metadata`.

**Composited or layered.** By default a file opens as it is displayed:
the format crates composite their animations and every frame comes out
as the whole canvas, at `+0+0` with `Blend::Source` (it replaces the
canvas) — ready to show, and a valid layer list. With
`OpenOptions::with_layers(true)` the gateway creates every decoder
whose option schema declares a `layers` option with `layers=true`: the
frames then come out as the file's own rectangles, each with its
offset, disposal and blending (the layer record, *Through the
registry*), and nothing is composited. A decoder that declares no such
option is created as always and its file opens composited; the flag is
never an error. `opens_layers(ctx, format)` answers beforehand, a
`layers` entry in `OpenOptions::decoder_options` wins over the flag,
and `LayerSequence::open` / `LayerSequence::decode` are the layered
open as a sequence. Built or edited lists set the fields per frame.

Layered and composited opens of one file state the same canvas, loop
count and background and play the same pictures (`coalesce` of the
layers = the composited frames, on the file's `canvas_background()`);
they differ in what a frame is. The pixel budget counts what is
decoded: each layer's own size, or each canvas.

#### The sequence

`layers::LayerSequence` is an animation as one value: the frames, and
what the animation states once — canvas size, background colour
(straight 16-bit RGBA, transparent black by default) and loop count.
`LayerSequence::new(frames)` takes the canvas and loop count from the
first frame; `from_file(&file)` (= `ImageFile::layers()`) reads the
file's loop count and the background its canvas is composited on;
`LayerSequence::open(ctx, path, &opts)` / `decode(ctx, bytes, &opts)`
open a file as its stored layers and return the sequence. Every frame
is put on the sequence's canvas. `coalesce`,
`optimize`, `deconstruct`, `flatten`, `mosaic`, `merge`, `remove_dups`,
`select`, `reverse`, `scale_delays`, `with_delay` are the operations
below run with the sequence's background, as are `optimize_frame`,
`optimize_plus`, `optimize_transparency`, `apply_disposal`,
`compare_clear`, `compare_overlay`, `remove_zero`, `clip_to_canvas`,
`translate`, `trim_bounds` (the canvas becomes the bounding box),
`composite(&other, dx, dy)`, `append(direction)` and
`with_delay_ticks`; `encode(ctx, format, opts)` / `encode_detailed` /
`save(ctx, path, opts)` write it.

What an animation states once is held once. An opened file answers
`ImageFile::canvas_size()`, `loop_count()` and `background()` from the
stream parameters and the container metadata, and `ImageFile::layers()`
is the sequence.

**The background colour and the canvas.** `ImageFile::background()` is
the colour the file states (`background_color`: the GIF Background
Color Index entry, the WebP `ANIM` Background Color, PNG `bKGD`).
`ImageFile::canvas_background()` is the colour the canvas starts as and
`Dispose::Background` restores, which is what a sequence made from the
file composites on:

- GIF, WebP: the stated colour. For a GIF that is what `oxideav-gif`'s
  compositor and `ffmpeg` show after a "restore to background"
  disposal; ImageMagick shows the area transparent. The gateway keeps
  the format crate's reading, so `coalesce` of a layered open equals
  the composited open; `file.layers()?.with_background_rgba8([0; 4])`
  composites the ImageMagick way.
- PNG: none. `bKGD` is a suggestion for a viewer that cannot show
  transparency; an APNG canvas starts as, and is cleared to,
  transparent black whatever the chunk says. The colour is still
  reported by `background()`, carried by the pictures' container
  metadata and written back as `bKGD` on a save.

`LayerSequence::new(frames)` cannot know where its frames came from and
takes a `background_color` pair of the first frame as the background:
for frames of an opened PNG use `from_file`, or reset it. Per frame there is only what varies per frame: the
offset, the picture's own size, the delay, the disposal and the
blending. (`Image::page()` also reports the canvas size and
`Image::loop_count()` the play count so that a bare `&[Image]` list can
be composited and written without a second argument; they are two
plain fields of the picture, not a copy of anything on the heap.)

#### Depth and alpha

An operation works at the depth of its deepest frame: 8-bit `Rgba`,
16-bit `Rgba64Le` when a frame is deeper than eight bits, float
`RgbaF32Le` when one is float. The canvas is kept at that depth and
frames built from it come out in that layout, so a list played frame by
frame and the same list played from its coalesced frames show the same
pixels.

Alpha is straight (non-premultiplied). With `M` the full-scale value,
`s` OVER `d` is: `s` when `s.a = M` or `d.a = 0`; `d` when `s.a = 0`;
otherwise, with `A = s.a·M + d.a·(M − s.a)`, alpha `A / M` and each
colour `(s.c·s.a·M + d.c·d.a·(M − s.a)) / A`, in exact integer
arithmetic rounded to nearest at 16 bits (`M = 65535`). An 8-bit sample
`v` stands for `257·v` and the result is rounded to the nearest 8-bit
value. In float the same expressions are evaluated in `f64` with alpha
clamped to `[0, 1]` (colours are not clamped) and rounded to `f32`.
`Blend::Source` copies the frame's samples, alpha included. Two pixels
are *equal* when their samples are identical or both are fully
transparent: the colour under a zero alpha is never shown and never
reaches another pixel through OVER.
`LayerOptions::with_background_rgba_f32` sets a float background the
16-bit field cannot hold.

#### Operations

The `layers` module works on any such list, ImageMagick's `-layers`
vocabulary as `Imagick` exposes it. Every rule below was pinned with the
`magick` binary (7.1.2-29 Q16-HDRI) used as a black box: page geometry,
disposal and pixels of each frame compared on 519 generated animations
(opaque, 1-bit-alpha and semi-transparent; layered and coalesced) and on
18 GIFs written by `magick` and opened through `oxideav-gif`.

| Operation | What it does |
|---|---|
| `coalesce` | Plays the list on a canvas the size of the first frame's — a new one at every change of canvas (below) — (background: `LayerOptions::background`, transparent black by default) and returns every displayed canvas, `WxH+0+0`, as a frame that replaces the canvas (`Blend::Source`): a coalesced list coalesces to itself at every alpha. Disposal label: `Background` where the next frame clears a visible pixel, else `None`; the last repeats the previous. |
| `optimize_layers` / `optimize_layers_with(frames, &OptimizeOptions)` | The exact optimiser, for any list (layered or coalesced), one output frame per input frame. With `T` the picture a frame must show and `B` the canvas it is drawn onto, the frame is the bounding box of the pixels where `T ≠ B` (one pixel at `+0+0` when none differs). `B` depends on the disposal given to the frame before: the picture it showed (`None`), that picture with the frame's rectangle set to the background (`Background`), or the canvas that frame was drawn onto (`Previous`); the smallest box wins, ties in that order. The frame is an overlay (`Blend::Over`) when every pixel of the box is unchanged or shows itself drawn over `B` (`T` opaque or `B` fully transparent), else a replacement (`Blend::Source`). `coalesce` of the result shows the pixels of `coalesce` of the input, at every alpha and depth. `with_transparency(true)` makes every unchanged pixel of an overlay fully transparent; `with_dispose_background(false)`, `with_dispose_previous(false)`, `with_blend_source(false)` forbid what the target format cannot store — without `Source` a pixel that must lose opacity is erased by growing the rectangle the frame before disposes to the background (the growth counts as cost), and a list no allowed combination can express is `Unsupported`. |
| `apply_disposal` | The canvas each frame leaves for the next (after its disposal). |
| `compare_any` (`deconstruct`), `compare_clear`, `compare_overlay` | Frame 0 as is; each later frame cropped to the pixels of its rectangle that differ from the canvas the frames before it leave (each drawn at its offset replacing what it covers, on a transparent canvas, no disposal applied) — all of them / the ones turning transparent / the changed ones that are visible afterwards. A frame with nothing to keep is dropped. |
| `optimize_frame` | For a coalesced list (full canvas; else `InvalidData` "coalesce first"; each run of one size on its own): the smallest frames, choosing each disposal. Per transition the candidates are `None` (only when nothing visible must be erased), `Previous`, and `Background` with the previous window grown over the pixels to erase; cost = next window's area (+ the growth); ties go None → Previous → Background. An unchanged frame is a 1×1 transparent pixel at `-1-1`. |
| `optimize_plus` | `optimize_frame` plus a fourth candidate, ranked before `Background`: keep the frame (`None`, zero delay) and add a clearing frame over just the pixels to erase (`Background`, the delay), costed as both windows; frames identical to their predecessor (from the third on) fold into it. |
| `optimize_transparency` | Every pixel of an `Over` frame that leaves the canvas pixel under it unchanged becomes transparent. A `Source` frame (what `coalesce` and the decoders hand out) becomes the overlay that plays the same — unchanged pixels transparent — when every pixel of it equals the canvas pixel under it or shows itself drawn over it; else it is left whole (its transparent pixels erase, which an overlay cannot). Under `BackgroundRule::FirstFrameAlpha` a `Source` frame is always left whole. |
| `optimize` | `coalesce` → `optimize_frame` → `optimize_transparency` (`-layers optimize`). |
| `remove_dups` / `remove_zero` | Fold runs of identical frames (same size, offset, pixels) into the run's last, delays added / drop frames without a delay unless none has one. |
| `flatten` / `mosaic` / `merge` | One picture: every frame composited at its offset onto the first frame's canvas / that canvas grown right and down to fit every frame / a canvas just covering every frame (the page keeps the first canvas size and records the possibly negative corner). |
| `trim_bounds` | Offsets shifted so the frames' bounding box starts at `+0+0`; the canvas becomes that box. |
| `trim(image)` / `trim_to(image, border)` | One layer cut to its content — the box of the pixels that are not fully transparent / that differ from `border` — left where it was on its canvas (the page keeps the canvas, the offset moves), in its own layout where `Image::crop` can. No content: its top-left pixel. |
| `clip_to_canvas` | Every frame cut to the part inside its canvas; a frame wholly outside becomes one transparent overlay pixel that is not disposed. The list plays the same and every frame fits the canvas. |
| `append(frames, Direction)` / `append_with` | One picture: the frames' own pixels side by side from the left (`Horizontal`: widths add, tallest height) or stacked from the top (`Vertical`), copied without blending; the rest is the background. |
| `reset_page` / `repage(frames, page)` / `set_canvas(frames, w, h)` / `translate(frames, dx, dy)` | Page edits: forget every page (each picture its own canvas at `+0+0`) / give every frame a page (a side left at `0` keeps the frame's) / put every frame on a canvas, offsets kept / move every frame on its canvas. Pixels untouched. |
| `set_delay` / `set_delay_ticks` / `scale_delays(frames, num, den)` / `total_delay` / `set_loop_count` | Timing edits: one delay for every frame / the same in ticks at a rate / every delay × `num / den` (nearest nanosecond) / the sum / the loop count the list carries. |
| `select(frames, &indices)` / `reverse` | Frames by index in any order (repeats allowed; an index past the end is `InvalidData`) / last to first. A layered list means what it means in its order: select from, and reorder, a coalesced list and optimise afterwards. |
| `composite_layers(dst, src, dx, dy)` | Pair-wise composition of two lists (a one-frame list pairs with every frame of the other), the source placed relative to the destination frame's offset. |

**A change of canvas** — a frame whose canvas (its page size, or its
own size when it declares none) differs from the previous frame's, as
in an opened sequence whose size changed mid-stream — starts a new
canvas: nothing is composited or compared across it. `coalesce`,
`apply_disposal` and `optimize_transparency` restart from the
background on the new canvas; the `compare_*` operations keep the
first frame of the new canvas whole, as they keep frame 0;
`optimize_frame` / `optimize_plus` optimise each run of one canvas on
its own (so `optimize` of such a sequence replays to the same
pictures). `flatten`, `mosaic`, `merge` and `composite_layers` make one
canvas by definition and clip as described. The pinned `magick` lists
all keep one canvas, so the rule changes none of them.

For `coalesce`'s disposal labels, the `compare_*` operations and
`optimize_frame` / `optimize_plus` / `optimize`, a pixel counts as
*transparent* below half alpha (`< 128` at 8 bits), as `magick` does;
`optimize_layers` has no such threshold. Crops keep the source layout
(palette included) where `Image::crop` can.

Whole-canvas comparisons (the optimisers on coalesced input) and the
canvas copies `coalesce` hands out run in row bands on the thread
budget of `LayerOptions::with_threads(n)` /
`with_execution_context(&ctx)`; serial by default, the same output at
every budget.

Deliberate departures from `magick` 7.1.2:

- `optimize_plus` keeps the total delay. `magick` gives a clearing frame
  only the delay of the frame it follows, dropping delays it had folded
  in from identical frames.
- `optimize_transparency` leaves a semi-transparent pixel that equals
  the canvas pixel in place (drawing it over itself raises the alpha,
  so dropping it would change the picture); `magick` drops it. Opaque
  and fully transparent pixels are treated alike.
- `apply_disposal`: `magick -layers dispose` returns the first frame's
  canvas for every frame; the gateway returns what the disposal model
  defines.
- Background (default `BackgroundRule::Fill`): the canvas starts as
  `LayerOptions::background` exactly as given and `Dispose::Background`
  restores it, the specifications' model. `magick` starts the canvas
  as its background colour made opaque when the first frame has no
  alpha channel and made fully transparent when it has one, clears a
  `Background` disposal to transparent, and starts
  `-layers optimizetransparency` from transparent whatever the
  background: `LayerOptions::with_background_rule(BackgroundRule::FirstFrameAlpha)`
  applies that rule (below).

**`BackgroundRule::FirstFrameAlpha`**, for callers that must reproduce
`Imagick` results. Pinned on 600 random layered lists (two seeds; 6–14
pixel canvases, 2–5 frames with random offsets — negative and running
off the canvas — and disposals, half of them with an alpha-less first
frame, 0 / 255 alpha, an opaque `-background`), each operation against
its `magick` counterpart in geometry, disposal and every pixel:
`coalesce` 571 / 571 (`magick` refuses the other lists; the default
rule: 113), `optimize_transparency` 594 / 594 (the default rule: 87),
`optimize_frame` and `optimize_plus` of the coalesced list 571 / 571,
`compare_any` / `compare_clear` / `compare_overlay`, `flatten`,
`mosaic`, `merge`, `trim_bounds` 600 / 600 each. `optimize` matches
`-layers optimize` in geometry and disposal on 571 / 571 and in pixels
on 388; on the rest every differing pixel is one the gateway leaves
fully transparent (or, on 2 lists, opaque black over the same black)
where `magick` writes black at a partial alpha — on 165 of those 183
lists `magick`'s own output does not coalesce back to its `-coalesce`.
The gateway's optimised lists coalesce back to the original animation
on all 571, under either rule. A third seed (250 lists) adds random
delays (0 / 5 / 10 cs) and repeated frames and compares the delays as
well: `remove_dups` and `remove_zero` 250 / 250, every other operation
as above, `optimize_plus` 236 / 237 (the other is the delay departure
above).

For semi-transparent content (`0 < alpha < 255`) `optimize_frame`,
`optimize_plus` and `optimize` inherit `magick`'s 1-bit view: an
overlay window is composited again over the previous canvas, so such
pixels do not replay exactly (neither do `magick`'s) — use
`optimize_layers`, which does; and on 4 of the 519 animations (all with pixels below half
alpha) `optimize_frame` keeps a slightly larger last window than
`magick`. Opaque and 1-bit-alpha animations (every GIF) replay exactly
and match `magick` frame for frame (geometry, disposal, 120 dB PSNR).

#### Through the registry

The gateway reads and writes a layer sequence with the framework's own
carriers; nothing here is specific to a format.

| Field | Read by `open` from | Written by `encode_frames` / `LayerSequence::encode` to |
|---|---|---|
| Canvas size | the stream's `CodecParameters` `width` × `height` | the encoder's and the muxer's stream `width` × `height` |
| Loop count | `Demuxer::metadata` key `loop_count` (plays, `0` = forever; repeats from an `oxideav-gif` up to 0.0.17, recognised and converted — *Layers*) | the `loop_count` option of the encoder (when its schema declares one) and of the muxer's stream parameters, in the option's unit (plays; a GIF's is repeats); the key is not repeated in `Muxer::set_metadata` |
| Background colour | `Demuxer::metadata` key `background_color` (`BACKGROUND_COLOR_KEY`): straight RGBA in hexadecimal, `#rrggbbaa` or `#rrrrggggbbbbaaaa`, `#rrggbb` read as opaque (`parse_background` / `format_background`); used as the canvas fill except for PNG | `Muxer::set_metadata` key `background_color`, when the muxer carries it (`Muxer::carries_metadata_key`; else it is listed in `Encoded::metadata_dropped`). `LayerSequence::encode` adds it for a background other than transparent black |
| Delay | the packet's `duration` in the stream time base (*Timing*) | each packet's `pts` / `dts` / `duration` |
| Rectangle, disposal, blending | the frame's metadata blob of kind `image-layer` (`LayerRecord`), which a decoder attaches when created with its `layers` option (`OpenOptions::with_layers(true)` sets it where the decoder's option schema declares it) | a frame blob of kind `image-layer` on every frame, for an encoder whose `CodecCapabilities::embedded_blob_kinds` lists the kind; its canvas words are `0` — the canvas is the stream's size and is stated there only (`LayerRecord::on_stream_canvas`) |

`LayerRecord` is 28 bytes, little-endian: version `1`; disposal (`0`
unspecified, `1` none, `2` background, `3` previous); blending (`0`
over, `1` source); a zero byte; canvas width and height (`u32`, `0` =
the stream's); offset x and y (`i32`); the picture's own width and
height (`u32`).

- **Reading.** `OpenOptions::layers` puts `layers=true` in the
  parameters of each decoder implementation that declares the option
  (per candidate, like `threads`: a fallback implementation without it
  is created without it). A frame with the record is a layer of its
  stream's canvas: its planes hold the record's `width × height` (checked), and
  the picture gets the record's page, disposal and blending. The record
  is consumed — it does not stay among the picture's blobs. The pixel
  budget counts the layer's own size. A record that does not parse is
  `InvalidData`. A frame without the record is the whole canvas, as
  before.
- **Writing.** For a layered list on one canvas and an encoder that
  declares the kind, every frame is cut to the canvas
  (`clip_to_canvas`), converted to the encode layout and sent with its
  record; the stream is opened at the canvas size. `Encoded::layered()`
  reports it and `encodes_layers(ctx, format, &opts)` answers
  beforehand. Any other encoder — and a list spanning several canvases
  — gets the coalesced canvases. The record is the frame's own layer
  fields, written whatever the metadata strip rules say.

So coalesce → `optimize_layers` → encode keeps the optimiser's
rectangles in the file, and the file opens to the same layers. Which
disposals and blends a format can store is not declared anywhere in the
framework; restrict `OptimizeOptions` to the target's.

What the format crates do with it (their masters after gif 0.0.17,
png 0.1.16, webp 0.4.0; an older registration opens composited and is
written as full canvases, as before):

| Format | Loop count read / written | Layers read (`layers` option) | Layers written (record) | Background colour |
|---|---|---|---|---|
| GIF (`oxideav-gif`) | plays / the `loop_count` option, repeats | each §20 image: rectangle, disposal `0`–`3`, always `Over`; `Rgba` | rectangle and disposal as given; `Source` is written as `Over` (GIF has no replace: the same picture unless the layer has transparent pixels over painted canvas); alpha is 1-bit | read and written (Background Color Index); the canvas fill |
| APNG (`oxideav-png`) | plays / the `loop_count` option, plays | each `fcTL` rectangle: `dispose_op`, `blend_op` | `fcTL` rectangle, `dispose_op`, `blend_op`; `Unspecified` is written as none | `bKGD` read and written; not the canvas fill |
| Animated WebP (`oxideav-webp`) | plays / the `loop_count` option, plays | each `ANMF` rectangle (even offsets): blend bit, disposal none / background; `Rgba` | `ANMF`; an odd offset or disposal `Previous` is written as the frame that plays the same | read and written (`ANIM`); the canvas fill |
| JPEG XL (`oxideav-jpegxl`) | read / not written | not yet: composited | not yet: full canvases | — |
| HEIF / AVIF sequences | not surfaced | not applicable (samples are whole pictures) | not applicable | — |

A frame outside its canvas never reaches an encoder (`clip_to_canvas`
runs first). What a format cannot store is not declared anywhere in the
framework: where the table says a field is approximated, restrict
`OptimizeOptions` to the target's disposals and blends
(`with_blend_source(false)` for GIF, `with_dispose_previous(false)` for
WebP) and the file holds exactly the optimiser's frames.

Checked once against the three crates' masters with a scratch program
outside this repository (the gateway has no format dependency; the
permanent tests belong in the umbrella's `oxideav-tests`, listed in
*Testing*): a four-layer 32×24 animation with every disposal each
format has is written as layers by all three, reopens with
`with_layers(true)` to the same rectangles, offsets, disposals, blends
and delays, re-encodes to the same bytes, and reads back 0 / 1 / 3
plays as written (one play of a GIF: no looping block, `None`).
ImageMagick 7 reports the same geometry, disposal, delays and
iterations for the GIF and WebP files, and an ImageMagick GIF
(`-loop 3`, disposals background and previous) opens to the layers
`magick identify` lists, with 3 plays. `coalesce` of the layered open
equals the composited open for GIF and WebP. For an APNG without an
alpha channel they differ in one way: `oxideav-png`'s composited frames
are `Rgb24`, so an area cleared by `dispose_op` background comes out
opaque black, where the layers composite to transparent black (the
APNG rule).

On the GIFs whose decoded frames equal `magick anim.gif -coalesce` (12
of 18), `optimize` of them matches `magick anim.gif -layers optimize`
in geometry and disposal on every one, and in pixels (120 dB PSNR) on
10 — on the other two (one animation, plain and pre-optimised) `magick`
itself shifts colours while optimising (its first frame is 33 dB from
its own `-coalesce`). Five differ before any layer operation, in how
`oxideav-gif` paints what no frame covers (transparent; `magick` uses
the background colour) and what `Background` disposal restores (the
background colour; `magick` clears to transparent); one has a frame
running off the logical screen, which `oxideav-gif` refuses. (Those
figures are from the composited open of `oxideav-gif` 0.0.17.)

#### Speed

`cargo bench --bench layers`: a 100-frame 1920×1080 animation — an
opaque first frame, then 320×240 sprites with a transparent surround
cycling through the three disposals — frames per second, release
build, one thread, on a machine shared with other builds (medians; the
figures move by some 10 % between runs).

| Operation | Before | After | With 4 threads |
|---|---|---|---|
| `coalesce` (layered list in) | 277 | 2092 | 2247 |
| `optimize_frame` (coalesced list in) | 78 | 1652 | 2270 |
| `optimize_transparency` | 2413 | 5828 | 5703 |
| `optimize` (layered list in) | 57 | 812 | 901 |
| `optimize_layers` (coalesced list in) | — | 1041 | 1253 |
| `optimize_layers` (layered list in) | — | 2331 | 2413 |

Before, every frame was converted to a 16-bit raster, the canvas was
cloned twice a frame and compared whole for every candidate disposal,
and pixels were read one at a time. The work went in two passes.

1. The engine: an `Rgba` frame is read in place; a draw touches the
   drawn rectangle and a disposal the disposed one (`Dispose::Previous`
   saves that rectangle, not the canvas); a comparison skips equal row
   segments with a slice comparison. That gave `coalesce` 1385,
   `optimize_frame` 576, `optimize` 295, `optimize_layers` 103
   (coalesced in).
2. A sampled profile of that state: `coalesce` — the copy of the canvas
   each output frame is, 65 %; OVER on the sprite, 13 %; finding the
   first and last changed pixel of a row, 10 %. `optimize_frame` — that
   same search, 46 %; row comparisons, 37 %. `optimize_layers` on
   coalesced input — the search, 40 %; row comparisons, 28 %; canvas
   copies, 15 %; clearing disposed canvases, 8 %. The search being the
   largest stage of both optimisers, they now find the box of changed
   pixels once per frame and compare every candidate inside it, and
   the search skips equal runs 32 pixels at a time.

What is left of `coalesce` is the copy of the canvas each output frame
is, which is why threads add little there: the copies are bound by
memory bandwidth. Output is the same at every budget. `optimize_layers`
brings this animation to 4.29 % of its coalesced area.

**One picture.** `cargo bench --bench single` measures what the gateway
itself costs on a one-picture file — open + decode and encode through
the registry with the test fixture's stored-bytes format, so no codec
work is in the figures — as the median time of a call, its heap
allocations and the bytes they ask for. The layer model adds nothing to
this path: a picture's layer fields are plain values inside `Image`
(208 bytes in all), no record is attached or looked for beyond one
blob-kind lookup on the decoded frame, and the layered branch of an
encode is taken for lists of more than one frame only.

| Case (1920×1080 `Rgba` unless noted) | Time | Allocations | Bytes asked for |
|---|---|---|---|
| open + decode | 448 µs | 43 | 33 446 992 |
| open + decode, default, before → after `OpenOptions::layers` was added (interleaved runs) | 462–473 → 462–482 µs | 43 → 43 | 33 446 992 → 33 447 000 |
| open + decode, `with_layers(true)` on a decoder without the option | as above | 43 | 33 447 000 |
| encode, before | 679 µs | 194 | 49 774 112 |
| encode, now | 680–730 µs (run-to-run spread) | 87 | 49 773 458 |
| open + decode, 64×64 (before → now, interleaved runs) | 3.19–3.37 → 3.14–3.28 µs | 43 → 43 | 334 928 → 334 936 |
| encode, 64×64, before → now | 8.4 → 7.9 µs | 194 → 87 | 106 016 → 105 362 |
| encode, `Yuv420P`, before → now | 290–310 µs | 182 → 92 | 21 780 456 → 21 779 938 |

The layered open costs the default open nothing: the flag is one
boolean in the decoder recipe (the 8 bytes above), the option is set
only on a decoder that declares it, and the loop-count rule consults
the registry only for a `gif` file that states a finite count.

The 107 allocations an encode lost were the pixel-format ladder
formatting every candidate layout's name into a `String` several times
per candidate; it reads the name from a stack buffer now, the order
unchanged. The bytes are the pictures: the input slice copied once
(`decode_bytes`), the fixture's own buffers, and on encode one copy of
the planes into the `Frame` the encoder is sent (`Encoder::send_frame`
takes a frame that owns its planes).

## Testing

Unit tests run against a synthetic `OXIM` container + codec pair
registered exactly like a sibling crate (probe by magic and by extension
hint, 16 packed and planar layouts including CMYK, `Pal8` with its
palette and its alpha record, stream and frame blobs through open /
encode with every precedence, replacement and strip rule, the legacy
adaptations, exact 16-bit views, multi-frame timing in every mode,
allow / deny lists, the execution budget reaching every decoder and
encoder through the context and the `threads` option, a decoder whose
output label differs from — or replaces a missing — stream label, the
ladder against a layout-refusing codec, a JPEG-like declared set with
CMYK, an all-opaque alpha source, an encoder that declares no layouts
(colour before grey) and a layout-refusing muxer, mixed geometries into
a multi-stream container and into a one-geometry one, the layer model
and every `layers` operation against geometry, disposal and pixels
recorded from `magick` (plus replay invariants: an optimised list
coalesces back to the original animation), the exact optimiser's
identity `coalesce ∘ optimize_layers = coalesce` on random animations
(every disposal × blending pair, frames partly and wholly outside the
canvas, all alpha values, 8-bit / 16-bit / float, coloured backgrounds
under both rules, every restriction of the optimiser, thread budgets),
OVER against its definition in exact rational arithmetic, a mock
layered format (`OXLY`: container, a codec that declares the layer
record and one that does not; its decoder composites by default and
hands out the stored rectangles under the `layers` option, as the
format crates do, and it is also registered under the names `gif` —
reporting its loop field as plays, and raw as `oxideav-gif` did up to
0.0.17 — and `png`) for the registry round trips — layers
written and read back byte for byte, coalesce → optimise → write
keeping the rectangles, canvas / loop count / background carried, a
malformed record refused, the pixel budget counting layers at their
own size and canvases at theirs, the default open composited and the
layered open asking for the option, a decoder without the option, the
caller's own `layers` option, plays read and written with both GIF
conventions, `bKGD` reported but not composited on — the list edits, a sweep that runs when the `magick` executable
of the pinned version is on the path (60 random 1-bit-alpha layered
lists: `coalesce` and `optimize_frame` 58 / 58 in geometry, disposal
and pixels — the reader refuses two lists — `compare_any` 60 / 60,
`optimize` in geometry and disposal on every list it accepts), loop
counts, layered lists
written as displayed, zero delays, mid-stream shape changes (stub
decoders that emit `Frame::StreamParams` with and without a generation
bump, while decoding and while draining after `flush`, that only bump
the generation, and that change silently: true shapes, `max_frames`
and the pixel budget counting pictures only, the layer operations
re-planning at the change, a multi-geometry save round trip, a strict
encoder that refuses the event never receiving it), `support` /
`can_open` / `codec_only_formats`, options, limits, every error
variant). The umbrella's `crates/oxideav-tests/tests/image_gateway*.rs`
run the gateway over the real format crates through
`oxideav_meta::register_all`.

### Cross-crate tests (umbrella)

The crate has no format dependency, in tests either, so what needs the
real format crates is tested in the umbrella's `oxideav-tests`:

- per format (`gif`, `png`, `webp`): a layered list → `encode_detailed`
  reports `layered()`; `OpenOptions::with_layers(true)` reopens it to
  the same rectangles, offsets, disposals, blends and delays; a second
  encode of those frames gives the same bytes;
- per format: the default open equals `coalesce` of the layered open on
  `ImageFile::canvas_background()` (for PNG with an alpha layout, see
  *Through the registry*), and `opens_layers` / `encodes_layers` are
  `true`;
- per format: `SaveOptions::with_loop_count(n)` for `0`, `1`, `2`,
  `65 536` reads back as `n` plays (a GIF's one play: `None`), and a
  reopened file re-encoded without a count keeps it;
- GIF: a file with a NETSCAPE2.0 field of `2` reads 3 plays, the bytes
  of the Looping block for `with_loop_count(3)` hold `2`;
- `background_color`: written and read back by GIF and WebP and used
  as the canvas fill; PNG `bKGD` read back by `background()`,
  `canvas_background()` `None`, and still in the file after a re-encode;
- cross-format: a GIF opened as layers and saved as APNG and as WebP
  plays the same (`coalesce` equal on a transparent background);
  `OptimizeOptions` restricted to the target (`with_blend_source(false)`
  for GIF, `with_dispose_previous(false)` for WebP) round-trips the
  optimiser's rectangles exactly;
- `coalesce → optimize_layers → save → open layered`: the file's frame
  areas are the optimiser's;
- when `magick` is on the path: geometry, disposal, delay and
  iterations of the written GIF / WebP as `magick identify` reports
  them, and an ImageMagick-written layered GIF opened as layers.

## Survey: metadata and palette alpha across the image crates (round 476)

Read-only survey of the 25 registered image crates on 2026-10-15, the
day core 0.1.40 (blobs + palette alpha) was released. Legend — **L1**:
the crate's standalone `Metadata { icc, exif, xmp }` / `Palette`
carries it; **field**: the Layer-1 field exists but the format has no
native carriage the crate reads; **—**: the format has no such thing;
**blob**: pushed through the registry on `CodecParameters::blobs` or the
frame record; **legacy**: reaches the registry through another public
field; **lost**: carried at Layer 1 but dropped on the registry path.
Every crate has the contract's `Metadata` struct; on survey day **none
pushed a blob through the registry yet** (0 of 25), so the gateway
surfaced blobs only from the synthetic fixture — the per-crate asks
below were the adoption wave.

**Round 478 update** (from the round-477 rulings in
`IMAGE_CRATE_API.md`, not re-measured here): tiff, mjpeg (JPEG still +
MJPEG), jpegxl, gif, tga and iff now push ICC / Exif / XMP (tiff also
IPTC) through the registry as blobs — stream-level from the demuxer,
per picture on the frame record — and their registry encoders write
them back with the frame blob overriding the stream blob of the same
kind; format-native extras ride as custom kinds named
`<crate>-<chunk>` (`gif-comment`, `tga-extension-area`, `iff-anno`,
…). gif, tga and iff attach the palette-alpha record and stay `Pal8`.
The table below is the round-476 baseline; the six rows above are
closed asks. Note the "codec-only" wording in the webp / jpegxl cells
was already wrong on survey day — both register a container (see
*Format resolution*); the blobs land on the frame record and
`params.blobs` as the cells say.

| Format | ICC | Exif | XMP | Palette alpha | Registry today | Ask (for that crate's seat) |
|---|---|---|---|---|---|---|
| png | L1 `iCCP` | L1 `eXIf` | L1 `iTXt XML:com.adobe.xmp` | L1 `tRNS` → **legacy** (demuxer `extradata` = `IHDR ‖ len ‖ PLTE ‖ len ‖ tRNS`), **adapted** by the gateway | no blobs; decoder attaches the palette only | demuxer pushes ICC / Exif / XMP on the stream; decoder attaches the alpha record on `Pal8` frames; encoder reads `params.blobs` + the alpha record instead of the split-less `PLTE ‖ tRNS` extradata |
| mjpeg | L1 `APP2` | L1 `APP1` | L1 `APP1` | — | none | demuxer / decoder push the three; encoder writes them from `params.blobs` |
| tiff | L1 tag 34675 | L1 Exif IFD | L1 tag 700 | — (colour maps are opaque) | none | per-page blobs on each frame's record (pages differ), the first page's on the stream; encoder writes from both |
| gif | L1 `ICCRGBG1012` | L1 app ext | L1 `XMP DataXMP` | L1 transparent index → **lost** for stills (`Pal8` without alpha; `Rgba` only when the 256-entry table has no free slot); animations are composited `Rgba` | none | stills attach the alpha record (transparent index → alpha `0`); encoder maps a `Pal8` input with an alpha record to the GCE transparent index; blobs on the stream |
| webp | L1 `ICCP` | L1 `EXIF` | L1 `XMP ` | — | none through the registry (the direct factory `make_encoder_with_metadata` embeds metadata; the registry encoder does not) | codec-only: decoder puts the three on the frame record; registry encoder reads `params.blobs` |
| heif | L1 `colr` `prof` | L1 `Exif` item | L1 `mime` item | — | none | primary item's three on stream 0; per-item blobs on burst / sequence frames; writer embeds from `params.blobs` |
| avif | L1 | L1 | L1 | — | none | rides heif: same ask |
| jpegxl | L1 codestream ICC | L1 `Exif` box | L1 `xml ` box | — | none | codec-only: frame record; encoder from `params.blobs` |
| jpeg2000 | L1 `jp2h` `colr` | field | field | — (`pclr` opaque) | **legacy, not adaptable**: demuxer string `icc = present` | push the profile bytes as a blob instead of the marker |
| jpegxs | field | L1 file-format box | field | — | **legacy, not adaptable**: demuxer string `exif = present` | push the Exif bytes as a blob instead of the marker |
| openexr | — | — | — | — | none | none (header attributes are not a well-known kind; a `custom("exr-attributes")` blob is the crate's call) |
| bmp | L1 V5 embedded profile | — | — | — (`RGBQUAD.rgbReserved` is reserved, not alpha; the crate decodes entries opaque) | none | ICC on the stream; no palette-alpha ask |
| tga | — | — | — | L1 32-bit colour map entries → **lost** (registry `to_rgb()`) | none | attach the alpha record for 32-bit colour maps; encoder writes it back |
| pcx | — | — | — | — | none | none |
| pbm | — | — | — | — | none | none |
| farbfeld | — | — | — | — | none | none |
| wbmp | — | — | — | — | none | none |
| hdr | — | — | — | — | none | none |
| ico | via PNG entries (L1 passes `Metadata` to the png member) | same | same | — (every entry decodes to `Rgba`; PNG `tRNS` and the BMP AND mask are applied) | none | per-entry frame blobs from PNG entries |
| dds | — | — | — | — | none | none |
| pict | — | — | — | — | none | none |
| icer | — | — | — | — | none | none |
| iff | — | — | — | L1 transparent colour key → **lost** (registry palette RGB only) | none | attach the alpha record from the key; encoder maps it back |
| qoi | — | — | — | — | none | none |
| svg | — | field | field | — | none | none |

Totals on survey day: ICC natively carried at Layer 1 by 11 formats,
Exif by 10, XMP by 9, palette alpha by 4 (png, gif, tga, iff); as blobs
through the registry: 0 / 0 / 0 / 0; legacy through the registry: 1
(png palette alpha, adapted) + 2 markers without bytes (jpeg2000,
jpegxs). After round 477: blobs through the registry from 6 crates
(tiff, mjpeg, jpegxl, gif, tga, iff), the palette-alpha record from 3
(gif, tga, iff; png still legacy-adapted).

**Adaptations the gateway applies (read side, withdrawn once the crate
adopts the record):**

- `png` streams: the demuxer's `extradata` layout above is public and
  unambiguous (colour type at `IHDR[9]`, both lengths always present),
  and for colour type 3 the `tRNS` data is one alpha byte per palette
  entry in entry order — the palette-alpha record exactly. When a `Pal8`
  picture arrives with a palette and no alpha record, the gateway lifts
  the `tRNS` tail into one (a tail longer than the palette, or an empty
  one, is left alone).

No other legacy field is adapted: the `present` markers carry no bytes,
and the encoder-side `PLTE ‖ tRNS` blob of png has no split point.

**Rulings recorded this round** (for `IMAGE_CRATE_API.md`): the
precedence rule (frame blob overrides stream blob of the same kind); the
single-picture promotion (a still's frame blobs are also the stream's
when it is encoded alone); `SaveOptions::blobs` replace by kind; RGB and
grey views drop palette alpha without compositing; a palette with a
non-opaque entry counts as an alpha source for the ladder; no record
means opaque.
