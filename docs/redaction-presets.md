# Local redaction rules and batch review

In Windows Ledge Grab, open **Settings → Redaction rules**. Edit the local
`redaction-presets.txt` in your text editor, then restart Ledge Grab. Use one
literal rule per line. Blank lines and lines beginning with `#` are ignored.

```text
name: Example Studio
domain: example.test
email: producer@example.test
phrase: Project Placeholder
```

These aren't regular expressions. Matching ignores case, tolerates OCR spaces
near address punctuation, and checks term boundaries so a name doesn't match
in the middle of a different word. A domain rule can match an actual subdomain.
The built-in detectors still run. The same rules screen B-mode suggestions,
future OCR filenames, and the terms kept in the shelf search index. If the
file is invalid, Settings reports it and the app pauses indexing and automatic
OCR naming until you fix it and restart. The overlay can still show built-in
suggestions, but tells you the rules need fixing.

### What happens to search on upgrade?

The first start after upgrading, or the next start after changing the rules,
clears the old OCR term index. It does **not** delete, rename or re-encode any
captures, or change shelf order, dates, pins, Hidden state or the index toggle.
New shots are still indexed when the switch is on. To bring older shots back
into search, run **Index existing shots** manually. Outdated terms stop matching;
this isn't a promise of forensic erasure of database files or backups. Use separate
profiles if you switch back to an earlier test build.

### Batch export-only PNG copies

Use PowerShell on Windows. Piping the GUI-subsystem executable's output through
`Out-Host` makes PowerShell wait for it:

```powershell
.\target\release\ledge-grab.exe --redact-pngs --out .\redaction-review .\shot-one.png .\shot-two.png | Out-Host
```

`--out` must name a **new directory**. Optionally pass `--presets PATH` to use
another literal rules file for that run. The helper works on separate pixel
copies and burns opaque black rectangles into detected regions. It never edits
originals, embeds them behind the masks, or changes existing PDF behavior.

- **Scanned:** OCR completed, no matching rules were found. Review the whole image.
- **Needs review:** OCR matched and masked one or more regions. Review all output.
- **Couldn't scan:** the file or OCR failed. No batch is published; fix or remove the
  failing input and rerun. Output is not a guarantee that OCR detected every secret.

For a native smoke test use fabricated material, including a line reading
`Password:` above a dummy value and a client phrase with surrounding punctuation.
Check **B** suggests the masks, the filename/search never uses the matched terms,
and the output copies are opaque at the masked coordinates. A second run with
an unreadable PNG should leave no output directory. Compare original SHA-256s
before and after.
