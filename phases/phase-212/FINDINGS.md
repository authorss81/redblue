# Phase 212 — Follow-up findings

## Window pixel readback cap (design limitation)

- **Location**: `src/window.rs` (`MAX_PIXEL_LIST_BYTES = 256 * 1024`, `pixels_with`)
- **Observed behaviour**: `window.pixels(handle)` refuses any surface over 256 KiB
  (65536 pixels, i.e. a 256x256 frame), while `window.open` accepts up to 16 MiB and
  `window.present` requires the full `width * height * 4` list. A 640x480 or 512x512
  window can therefore be filled and presented but never read back through
  `window.pixels`.
- **Why it exists**: each surface byte becomes one boxed list value, so lifting the
  cap to the full 16 MiB surface would materialise 16,777,216 list values per call.
- **Suggested follow-up**: add bounded region/row readback (for example
  `window.pixels_region(handle, x, y, width, height)` or row-at-a-time readback)
  and/or raise the readback ceiling for pixel-oriented queries without enumerating
  the whole surface as a list in one call.
- **Status**: documented in `SPEC.md`, `README.md` and `REPORT.md` Known gaps; not a
  security or gate defect for this phase.
