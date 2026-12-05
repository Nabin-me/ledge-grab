#!/usr/bin/env python3
"""Verify Scroll to PDF outputs using PyMuPDF + Windows offline OCR.

Checks:
- Valid multi-page or single-page Letter PDF (612 x 792 pt)
- Exact embedded image dimensions (optional width check for DPI/region accuracy)
- Ordered, unique row/message IDs from expected start to end (no duplicates, no gaps)
- Sticky header appears at most once (never repeated on every scroll step)
- Forbidden text (e.g., outer pane content or loading placeholders) is absent
- Diagnostic log files exclude screenshots and chat text
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

import pymupdf


OCR_PS = r"""
param([Parameter(ValueFromRemainingArguments=$true)][string[]]$Paths)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics.Imaging, ContentType=WindowsRuntime]
$null = [Windows.Media.Ocr.OcrEngine, Windows.Media.Ocr, ContentType=WindowsRuntime]
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
})[0]
function Await($op, $type) {
    $m = $asTaskGeneric.MakeGenericMethod($type)
    $t = $m.Invoke($null, @($op))
    $t.Wait()
    return $t.Result
}
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
if (-not $engine) { throw "OcrEngine unavailable" }
$results = @()
foreach ($p in $Paths) {
    $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($p)) ([Windows.Storage.StorageFile])
    $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
    try {
        $decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
        $bmp = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
        try {
            $ocr = Await ($engine.RecognizeAsync($bmp)) ([Windows.Media.Ocr.OcrResult])
            $lines = @($ocr.Lines | ForEach-Object { $_.Text })
            $results += @{ path = $p; lines = $lines }
        } finally {
            $bmp.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}
ConvertTo-Json -InputObject $results -Depth 4 -Compress
"""


def run_ocr(image_paths: list[Path]) -> list[list[str]]:
    if not image_paths:
        return []
    with tempfile.NamedTemporaryFile("w", suffix=".ps1", delete=False, encoding="utf-8") as tf:
        tf.write(OCR_PS)
        ps_path = tf.name
    try:
        cmd = [
            "powershell",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            ps_path,
            *[str(p.resolve()) for p in image_paths],
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True, check=True)
        raw = proc.stdout.strip()
        if not raw:
            return [[] for _ in image_paths]
        data = json.loads(raw)
        if isinstance(data, dict):
            data = [data]
        return [entry.get("lines", []) for entry in data]
    finally:
        try:
            os.unlink(ps_path)
        except OSError:
            pass


def extract_page_images(pdf_path: Path, out_dir: Path) -> tuple[list[Path], list[tuple[int, int]]]:
    doc = pymupdf.open(str(pdf_path))
    if doc.page_count == 0:
        raise AssertionError(f"{pdf_path} has 0 pages")
    images: list[Path] = []
    dims: list[tuple[int, int]] = []
    for idx, page in enumerate(doc):
        rect = page.rect
        if abs(rect.width - 612.0) > 1.0 or abs(rect.height - 792.0) > 1.0:
            raise AssertionError(f"Page {idx + 1} is {rect.width}x{rect.height}, expected 612x792 Letter")
        xrefs = page.get_images(full=True)
        if len(xrefs) != 1:
            raise AssertionError(f"Page {idx + 1} has {len(xrefs)} images, expected 1")
        xref = xrefs[0][0]
        pix = pymupdf.Pixmap(doc, xref)
        dims.append((pix.width, pix.height))
        img_path = out_dir / f"page_{idx + 1:02d}.png"
        if pix.alpha:
            pix = pymupdf.Pixmap(pymupdf.csRGB, pix)
        pix.save(str(img_path))
        images.append(img_path)
    return images, dims


def check_log_privacy(log_path: Path) -> None:
    text = log_path.read_text(encoding="utf-8", errors="replace")
    forbidden_log_patterns = [
        r"\bROW\s+\d+",
        r"\bMESSAGE\s+\d+",
        r"Placement notes",
        r"Deliverable review",
        r"END OF (?:TEST )?THREAD",
        r"END OF INNER PANE",
        r"OUTER PAGE",
        r"STICKY HEADER",
        r"iVBORw0KGgo",
        r"base64,",
    ]
    for pat in forbidden_log_patterns:
        if re.search(pat, text, re.IGNORECASE):
            raise AssertionError(f"Diagnostic log leaked forbidden content matching /{pat}/: {log_path}")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("pdf", type=Path)
    ap.add_argument("--prefix", default="ROW", help="Row label prefix (e.g. ROW or MESSAGE)")
    ap.add_argument("--start", type=int, required=True)
    ap.add_argument("--end", type=int, required=True)
    ap.add_argument("--end-marker", default="END OF THREAD")
    ap.add_argument("--sticky-marker", default="")
    ap.add_argument("--forbid", action="append", default=[])
    ap.add_argument("--expected-width", type=int, default=0)
    ap.add_argument("--width-tol", type=int, default=12)
    ap.add_argument("--render-dir", type=Path, default=None)
    ap.add_argument("--log", type=Path, default=None)
    args = ap.parse_args()

    if not args.pdf.is_file():
        print(f"FAIL: missing PDF {args.pdf}", file=sys.stderr)
        return 2

    if args.log is not None and args.log.is_file():
        check_log_privacy(args.log)

    tmp_ctx = None
    if args.render_dir is not None:
        args.render_dir.mkdir(parents=True, exist_ok=True)
        out_dir = args.render_dir
    else:
        tmp_ctx = tempfile.TemporaryDirectory(prefix="lg-verify-")
        out_dir = Path(tmp_ctx.name)

    try:
        imgs, dims = extract_page_images(args.pdf, out_dir)
        widths = {w for w, _ in dims}
        if len(widths) != 1:
            raise AssertionError(f"Inconsistent page widths across pages: {dims}")
        w = next(iter(widths))
        if args.expected_width > 0 and abs(w - args.expected_width) > args.width_tol:
            raise AssertionError(f"Captured width {w} px != expected {args.expected_width}±{args.width_tol} px")

        page_lines = run_ocr(imgs)
        all_lines = [line for lines in page_lines for line in lines]
        full_text = "\n".join(all_lines)

        pat = re.compile(rf"\b{re.escape(args.prefix)}\s+(\d{{1,3}})\b")
        seen_order: list[int] = []
        counts: dict[int, int] = {}
        for line in all_lines:
            for m in pat.finditer(line):
                num = int(m.group(1))
                seen_order.append(num)
                counts[num] = counts.get(num, 0) + 1

        expected = list(range(args.start, args.end + 1))
        missing = [n for n in expected if counts.get(n, 0) == 0]
        dups = [n for n, c in counts.items() if c > 1]
        unexpected = [n for n in counts if n < args.start or n > args.end]
        if missing or dups or unexpected or seen_order != expected:
            raise AssertionError(
                f"Row mismatch: expected={expected[0]}..{expected[-1]} seen={seen_order} "
                f"missing={missing} dups={dups} unexpected={unexpected}"
            )

        if args.end_marker:
            if args.end_marker.lower() not in full_text.lower():
                raise AssertionError(f"Missing end marker {args.end_marker!r} in OCR output")

        if args.sticky_marker:
            sticky_hits = len(re.findall(re.escape(args.sticky_marker), full_text, re.IGNORECASE))
            if sticky_hits != 1:
                raise AssertionError(f"Sticky header {args.sticky_marker!r} appeared {sticky_hits} times, expected 1")

        for bad in args.forbid:
            if bad.lower() in full_text.lower():
                raise AssertionError(f"Forbidden text {bad!r} appeared in PDF")

        print(
            f"OK {args.pdf.name}: pages={len(imgs)} dims={dims} rows={expected[0]}..{expected[-1]}"
        )
        return 0
    finally:
        if tmp_ctx is not None:
            tmp_ctx.cleanup()


if __name__ == "__main__":
    raise SystemExit(main())
