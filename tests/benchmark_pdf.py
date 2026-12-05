#!/usr/bin/env python3
"""Benchmark a Ledge Grab RGB screenshot compilation. Requires PyMuPDF and Cargo.

Run: python tests/benchmark_pdf.py "old compilation.pdf"
Time repeated exports: python tests/benchmark_pdf.py "old compilation.pdf" --production-only --repeat 3 --reverse
Original PNG scanlines are recovered byte-for-byte for the production writer.
Each trial is checked against the original embedded RGB pixels and a 96 dpi
render of every page. Timings exclude building, extracting inputs, writing the
result to disk, and checking it.
"""
import argparse
from itertools import chain
import os
from pathlib import Path
import re
import shutil
from statistics import median
import struct
import subprocess
import tempfile
from time import perf_counter
import zlib

import pymupdf


def source_image(page):
    images = page.get_images()
    if len(images) != 1:
        raise ValueError(f"Page {page.number + 1} must contain a single screenshot")
    xref, mask, width, height, depth, space, _, _, codec = images[0]
    if (mask, depth, space, codec) != (0, 8, "DeviceRGB", "FlateDecode"):
        raise ValueError("Expected an RGB8 screenshot from the original PDF writer")
    for key, expected in (("Predictor", 15), ("Colors", 3), ("Columns", width)):
        actual = page.parent.xref_get_key(xref, "DecodeParms/" + key)
        if actual != ("int", str(expected)):
            raise ValueError(f"Unexpected PNG decode parameters on page {page.number + 1}")
    return xref, width, height


def png_chunk(tag, data):
    return (struct.pack(">I", len(data)) + tag + data
            + struct.pack(">I", zlib.crc32(tag + data)))


def extract_inputs(doc, directory, reverse):
    for i, page in enumerate(doc):
        xref, width, height = source_image(page)
        header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
        stream = doc.xref_stream_raw(xref)
        position = len(doc) - 1 - i if reverse else i
        (directory / f"{position:08}.png").write_bytes(
            b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", header)
            + png_chunk(b"IDAT", stream) + png_chunk(b"IEND", b"")
        )


def reference_trial(source, output, use_predictor):
    """Write a complete comparison PDF with zlib's maximum compression level."""
    with pymupdf.open(source) as doc:
        start = perf_counter()
        for xref in dict.fromkeys(source_image(page)[0] for page in doc):
            if use_predictor:
                rows = zlib.decompress(doc.xref_stream_raw(xref))
            else:
                rows = pymupdf.Pixmap(doc, xref).samples
            parms = doc.xref_get_key(xref, "DecodeParms")[1]
            doc.update_stream(xref, zlib.compress(rows, 9), compress=False)
            doc.xref_set_key(xref, "Filter", "/FlateDecode")
            doc.xref_set_key(xref, "DecodeParms", parms if use_predictor else "null")
        encoded = doc.tobytes(no_new_id=True)
        elapsed = perf_counter() - start
    output.write_bytes(encoded)
    return elapsed


def production_trial(directory, output):
    command = ["cargo", "test", "--locked", "--release", "pdf::tests::benchmark_merge",
               "--", "--exact", "--ignored", "--nocapture"]
    env = {**os.environ, "LEDGE_GRAB_BENCH_DIR": str(directory),
           "LEDGE_GRAB_BENCH_PDF": str(output)}
    result = subprocess.run(command, cwd=Path(__file__).resolve().parents[1],
                            env=env, stdout=subprocess.PIPE, text=True, check=True)
    match = re.search(r"merge_ms=(\d+)", result.stdout)
    if not match or not output.is_file():
        raise RuntimeError(f"Production benchmark did not complete:\n{result.stdout}")
    return int(match[1]) / 1000


def check_pages(source, output, reverse):
    pixels = 0
    with pymupdf.open(output) as candidate:
        if len(source) != len(candidate):
            raise AssertionError("Page count changed")
        for i, actual in enumerate(candidate):
            expected = source[len(source) - 1 - i if reverse else i]
            if expected.rect != actual.rect:
                raise AssertionError(f"Page geometry changed on page {actual.number + 1}")
            original = pymupdf.Pixmap(source, source_image(expected)[0])
            images = actual.get_images()
            if len(images) != 1 or images[0][1]:
                raise AssertionError(f"Expected one opaque screenshot on page {actual.number + 1}")
            decoded = pymupdf.Pixmap(candidate, images[0][0])
            if decoded.colorspace.name != "DeviceRGB":
                decoded = pymupdf.Pixmap(pymupdf.csRGB, decoded)
            if ((original.width, original.height) != (decoded.width, decoded.height)
                    or original.samples_mv != decoded.samples_mv):
                raise AssertionError(f"Embedded RGB pixels changed on page {actual.number + 1}")
            original_render = expected.get_pixmap(dpi=96)
            actual_render = actual.get_pixmap(dpi=96)
            if original_render.samples_mv != actual_render.samples_mv:
                raise AssertionError(f"Rendered pixels changed on page {actual.number + 1}")
            pixels += decoded.width * decoded.height
    return pixels


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--production-only", action="store_true", help="Skip the two zlib reference trials")
    parser.add_argument("--repeat", type=int, default=1, metavar="N",
                        help="Run and verify N separate production exports and report their median time")
    parser.add_argument("--reverse", action="store_true", help="Reverse the production input order")
    parser.add_argument("--reverse-output", type=Path, metavar="NEW_PDF",
                        help="Reverse the production input order and save the verified PDF")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat must be at least 1")
    if args.reverse_output and args.reverse_output.exists():
        parser.error("--reverse-output must point to a new file")
    reverse = args.reverse or args.reverse_output is not None
    size = args.source.stat().st_size
    print(f"Source PDF: {size:,} bytes", flush=True)
    with tempfile.TemporaryDirectory(prefix="ledge-pdf-bench-") as temp:
        work = Path(temp)
        with pymupdf.open(args.source) as original:
            if not len(original):
                raise ValueError("Empty PDF")
            extract_inputs(original, work, reverse)
            print(f"{len(original)} pages; zlib {zlib.ZLIB_RUNTIME_VERSION}; "
                  f"PyMuPDF {pymupdf.VersionBind}", flush=True)
            references = [] if args.production_only else [
                ("zlib-9, original PNG filters", True), ("zlib-9, raw RGB", False)]
            production_times = []
            production_trials = ((f"production {run + 1}/{args.repeat}", None) for run in range(args.repeat))
            for name, predictor in chain(references, production_trials):
                output = work / "candidate.pdf"
                elapsed = (production_trial(work, output) if predictor is None
                           else reference_trial(args.source, output, predictor))
                pixels = check_pages(original, output, predictor is None and reverse)
                n = output.stat().st_size
                print(f"{name}: {n:,} bytes, {100 * (1 - n / size):.2f}% smaller, "
                      f"{elapsed:.3f}s, {pixels:,} source pixels and all page renders identical",
                      flush=True)
                if predictor is None:
                    production_times.append(elapsed)
                if len(production_times) == args.repeat and args.reverse_output is not None:
                    with output.open("rb") as src, args.reverse_output.open("xb") as dest:
                        shutil.copyfileobj(src, dest)
                output.unlink()
            print(f"Production median ({args.repeat} runs): {median(production_times):.3f}s", flush=True)


if __name__ == "__main__":
    main()
