# OCR shelf search: Windows smoke test

Use a disposable profile and fake material only. Quit the regular copy first, then set a fresh data folder before you launch the feature build:

```powershell
cargo test --locked
cargo build --release --locked
(Get-Item .\target\release\ledge-grab.exe).Length
$env:LEDGE_GRAB_DIR = Join-Path $env:TEMP ('LedgeGrab-Ocr-' + [guid]::NewGuid())
.\target\release\ledge-grab.exe
```

1. Capture a tall page (use `Scroll` for a stitched PNG if your desktop is not tall enough). Use a headline near the top and **skybridge** below pixel row 1600. Include a fake address such as `ada@northlight.example`. Open the shelf, point inside it, and press **Ctrl+F**. **skybridge** should find the shot; the fabricated secret term **northlight** should not. Verify copy/paste and text editing in the focused field. Escape should close it and let you type in your original app.
2. Hide that shot. Open normal search again: no result. Open **Hidden**, then search again: it should be there. Delete it or let it age out; it should disappear from the search index.
3. Turn **Offline OCR index** off. Older search entries should be wiped. Capture another fake page while it is off, enable it again, and check that the page is still unindexed. Press **Index existing shots** and verify it appears when the scan finishes. This action doesn't modify or rename older screenshots.
4. Try a blank shot separately: the scan can succeed with nothing to find. An unavailable or failed Windows OCR scan is not marked indexed; Settings reports the outcome and manual backfill can retry it. Turn the index off during a large backfill and re-enable it; an earlier scan must not refill the cleared index.
5. Try a tiny-font two-column shot at 150% DPI. Check the edit field stays over the shelf, Windows text input goes to that field only while focused, and normal global capture shortcuts still work.

Compare raw, pre-installer EXE bytes with the baseline built on the same toolchain and updater settings. Windows OCR, UI focus, and DPI require a native Windows desktop; the geometry and FTS tests run without a live OCR engine. Linux does not expose OCR search.
