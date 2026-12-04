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
