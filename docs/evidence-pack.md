# Evidence-pack contract

This slice adds the review model, not a second shelf interface or a PDF encoder.
**Merge as PDF** still writes a plain, unredacted PDF in selection order. It
passes through the new plan using a compatibility adapter that rejects
metadata or statuses it cannot represent. The existing PDF compressor and
clipboard flow stay in place.

For an interactive review or the libdeflater handoff:

1. Supply pages with their exact source payload (e.g. a PNG path or a prepared
   frame), metadata, and coverage. The plan owns order. Move up/down and drop
   act on the plan only; no shelf records or originals are changed.
2. Enable time, app, and window title independently. All are off by default.
   Use the capture's recorded epoch milliseconds when known. Never guess
   window title from the app or filename; keep it blank until supplied.
   Changing or clearing a title only affects this plan.
3. If redacting, apply the slice-2 scanner to an export-only copy. Pass the
   **masked copy** with its status, never the original with the copy's status.
   `Scanned` means a scan ran, not that a page is safe. Use `NeedsReview`
   for findings or an unsuccessful scan and `Unredacted` when none was
   attempted. Never auto-substitute an original after a scan failure.
4. Implement `evidence_pack::Encoder<Source>`. It gets only the included
   pages, in their final order, with the filtered footer fields and the
   redaction/coverage flags. Keep the flags in the review and use the footer
   only when requested. Reject unsupported options rather than silently
   losing them. An empty plan never calls the encoder.

Scroll capture cannot currently prove it started at the top or reached the
bottom. Stops, limits and bad seams map to `ScrollPartial`; no observed
movement maps to `ScrollUncertain`, even after a good stitched prefix.
Neither maps to complete. The current shelf doesn't store a scroll page
manifest; the running capture exposes coverage from its stop reason. A later
encoder can pass that coverage along with each derived page.

## Windows CLI evidence bundles

Use an updater-disabled build and local disk paths. In PowerShell, `Start-Process
-Wait -PassThru` can capture the GUI-subsystem EXE's exit code. From cmd:

```bat
start "" /wait ledge-grab.exe --export-evidence --out "C:\review\take-1" "C:\shots\first.png" "C:\shots\second.png"
start "" /wait ledge-grab.exe --verify-evidence "C:\review\take-1"
```

Pass 1–99 PNGs in the desired page order. You can pass `--presets PATH` to
override the local rules or `--` before input paths. The destination must be
new; no files are added to the shelf or copied to the clipboard. Nothing is
published if any input cannot be scanned or the destination already exists.
The existing `--redact-pngs` command remains unchanged.

The folder contains `manifest.json` and numbered, flattened review PNGs only.
Manifest v1 is a closed canonical JSON shape: one ordered record per page,
with output byte count, lowercase SHA-256, `scanned` or `needs_review`, and
`unknown` coverage for standalone PNGs. Filenames, source paths, capture
metadata and OCR text from originals are not copied into the manifest or
embedded in the exported PNGs. Do not reformat or edit the manifest.

Verification is read-only and fails on a malformed manifest (including
duplicate keys), missing or extra entries, size/hash mismatch, or symbolic
links, directory junctions and other reparse points in accepted paths.
An unchanged manifest verifies consistency, not authorship, completeness of a
scroll capture, or whether OCR found every secret. Review every exported page
before sharing. Windows smoke test: verify a fresh bundle, change one PNG byte,
add an extra file, point the verifier at a junction to the intact bundle, and
try exporting to an existing destination. The last four operations must fail.
