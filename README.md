# tiny_csv

A fast Windows tool for measurement data: view, edit, calculate, plot. Made for CSV, and it also opens Excel, Parquet, MATLAB,
HDF5, compressed and binary files.
From 10 columns × 30,000 rows up to line scanner data with 2050 columns × 1,000,000 rows (14 GB).

**[Download](https://github.com/syncip/tiny_csv/releases/latest)**

| File | Purpose |
|---|---|
| `tiny_csv-win-Setup.exe` | Installs without administrator rights and updates itself |
| `tiny_csv-win-Portable.zip` | Unzip and run. Settings stay in the folder, updates are possible |
| `tiny_csv.exe` | Single file, no installation, no updates |

The files are not signed, so Windows SmartScreen may warn on first start ("More info" → "Run anyway").
On company computers a policy may block the program. The user interface is in German.

![Heatmap of a scanner file with Y taken from the encoder](docs/heatmap.png)
![The same data in 3D](docs/3d.png)
![Outlier removal with a preview of the affected points](docs/ausreisser.png)
![Two test runs with the same header, selected together](docs/diagramm.png)
![Best fit of one curve onto another, with a live preview](docs/bestfit.png)
![Table with a calculated column and summary rows](docs/tabelle.png)
![Column names are suggested while typing a formula, which can be added to several files](docs/formel.png)
![Import settings with preview and a custom time format](docs/einlesen.png)

*All images show synthetic data.*

## Features

**Layout.** Tabs switch between table, chart, heatmap and 3D. A ribbon shows the commands of the current view, side panels hold
the settings, and the status bar describes the file.

**Reading files.** Delimiter, decimal point or comma, encoding (UTF-8, ANSI, UTF-16), metadata, header row, unit row and
the first data row are detected, even if a parameter block sits between the header and the data. Exports of TwinCAT Scope are recognised with their channel names.
Everything can be corrected under "Einlesen": click the header row and the first data row in the preview, choose a
custom delimiter, or build your own date and time format from parts (`JJJJ_MM_TT`, `hh_mm_ss`, `TT.MM.JJJJ hh:mm:ss.fff`, …)
with the result shown next to a value from the file. The settings can be applied to any of the open files and remembered
for future files. Units can be assigned to whole column ranges such as `E:Z`.

**Other file types.** The type is recognised from the content, not from the extension.

| Type | Notes |
|---|---|
| `.csv.gz`, `.csv.zst`, `.zip` | If an archive holds several files, you choose which to open |
| `.xlsx`, `.xlsm`, `.xlsb`, `.xls`, `.ods` | Each sheet opens in its own tab |
| `.parquet` | All common compressions. List columns are skipped and named in a message |
| `.mat` | All versions including 7.3. Structs are split into their fields, and variables of equal length share one table. MATLAB objects such as `table`, `string` and `datetime` are not readable; convert them to a struct or numbers first |
| `.h5`, `.hdf5` | Numeric and text datasets |
| Binary | You describe the layout: header, byte order, and fields with type, count, unit, factor and offset. Raw bytes are coloured by field and a preview updates as you type. Layouts can be saved as templates and remembered per file extension |

These files are translated into a table when opened, so every view and calculation works with them. The original is never
changed; saving creates a CSV file. Tables above 256 MB are kept in a temporary file that deletes itself.

**Export.** "Export" writes CSV with any delimiter, decimal mark and encoding, a Parquet file or an Excel workbook (xlsx), for all
rows and columns or just a range, optionally every n-th row. In Parquet and Excel, numbers stay numbers and time columns
become timestamps; units go into the Parquet metadata and into a second header row in Excel.

**Invalid values.** Empty fields and text count as missing. Under "Einlesen" you can also declare substitute values such as
`-999` (or let the program look for them) and a valid range per column range, and either leave a gap or use a fixed value.
The rule applies to charts, heatmap, 3D, statistics, filters and formulas alike, and the file itself stays untouched.

**Table.** Edit cells and headers, insert or delete rows and columns, find and replace, undo. This also works for files
larger than memory. Unchanged rows are saved byte for byte.

**Formulas.** A cell that starts with `=` is calculated: `=MITTELWERT(B22:B100)`, `=MAX([Kraft])`. Click or drag cells to
insert references. Drag the small square at the corner of the selection to fill down, or double-click it to fill to the last row, even with millions of rows. Calculated columns such as `([Kraft] - B3) * 9,81` follow every change, and summary rows
(sum, mean, minimum, maximum, standard deviation, …) are added above the data with one click, for one column or for thousands at once.
Besides the usual arithmetic there are functions for measurement data: filters (Savitzky-Golay, Hampel, band-pass, …), rolling
statistics, scatter and distribution, trend removal, and handling of unreadable values (fill gaps, limit the valid range).
Column names and functions are suggested while typing, and any part of a long name is enough to find it.
A calculated or filtered column goes next to its source, to the far right end, or replaces the source, and can be added to several open files at once. CSV cannot store formulas, so the saved file contains their results.

**Charts.** Line, scatter, bar, histogram and frequency spectrum. Zoom with the mouse wheel (Ctrl: X only, Shift: Y only),
by dragging a rectangle or with the buttons, and pan with the middle mouse button at any time. Show everything in one chart, or split it by unit or by column with a shared X axis.

**Cursors.** The cursor button next to "Messen" places two vertical cursors A and B in the chart. Drag or click to move the nearer one;
the side panel lists X and Y of every curve at both cursors, the difference and, for time axes, 1/Δ in Hz. "Werte kopieren" copies
the table for Excel.

**Measuring.** "Messen" works in charts, heatmap and 3D. In a chart, drag frames or click points on one or all curves to get count, minimum,
maximum, mean, median, standard deviation and more. Linear, quadratic, cubic and exponential regression, polynomials up to degree 9, power (y = a·x^b) and logarithmic fits are drawn with equation and R². With several files open, only the files ticked together are measured.
In the heatmap, frames also give a fitted plane and a quadratic surface. In 3D, click single points; frames are drawn in the heatmap.

**Deleting points.** "Punkte löschen" marks points in the chart, across several curves and files at once. Delete either only the values
or the whole rows; the tables follow, and one undo step restores all files.

**Frequency spectrum (FFT).** Sampling rate from the X column or typed in, window function, peak, RMS or power density, decibels, logarithmic
frequency axis, averaging over segments with overlap, frequency range, and only a part of the recording. The strongest frequencies are listed.

**Linking files.** "Dateien verknüpfen" brings columns of one file into another, for example the travel of a testing machine into the
recording of a sensor, so that the sensor value can be drawn over travel. The files may have different sampling rates and lengths, and the source does
not even need a time column. If both files contain a signal that changes at the same moments (force and strain, say), start and sampling rate are found
automatically from its jumps and kinks; otherwise match by clock time, by equal duration, or type the values in. A preview shows both signals on top of each other.
Values between measuring points are interpolated linearly, smoothly, as a mean or as the nearest value; before and after the source they stay empty, hold the
last value or are extrapolated. The new columns behave like any other: use them as X axis, filter, fit, save and export them.

**Checking data.** "Daten prüfen" goes through every numeric column: missing values, sensors that got stuck, signals clipped at their limit, and
for the time column the actual sampling rate, gaps and jumps backwards. A click leads to the spot in the table.

**Repeated trials and sensor characteristics.** "Mittel, Kennlinie" in the chart averages repeated trials at common X positions and shows the
standard deviation as a band, loading and unloading separately if you like. With a known quantity on X, such as the force of a testing machine, it gives
sensitivity, zero point, linearity, hysteresis and repeatability of a sensor, and adds the calibrated quantity to the table as a formula. Results
open as a new table.

**Record of the evaluation.** "Protokoll" under "Mehr" lists, for every open file, path, SHA-256 checksum, how it was read, and each change:
formulas, linked columns and their time mapping, replaced and deleted values, plus the preprocessing of every curve. Saved as Markdown, with room for a remark.

**Saving an evaluation.** "Auswertung speichern" under "Mehr" writes a small `.tinycsv` file that refers to the open files and
records how each was read, its calculated and filtered columns, the curves with their preprocessing, offsets, best fit and axes,
and the zoomed range. Opening it (also by drag and drop or from the recent files) reads the original files again and rebuilds
everything, so an evaluation can be continued later or applied to updated data. If the folder has moved, files are found relative
to the evaluation. Changes that only exist in the table, such as edited cells or deleted rows, are named before saving: save
those files first, and the evaluation refers to the saved state.

**Finding columns.** Wherever a column is chosen, typing narrows the list: "last" shows every column with "last" in its name.

**Several files at once.** Tick which of the open files belong together, or take all with the same header in one click.
Column selection, X axis and preprocessing then apply to all ticked files. Columns are matched by name.
"Alle schließen" closes every open file, after asking whether to save changes.
A file opened later joins in: if its header matches, it is read with the same settings as the others (header row, units, invalid values),
gets the calculated and filtered columns that were made for all of them, and appears in the chart with the same preprocessing.

**Several axes.** Under "Achsen" each unit or each curve can have its own Y axis, and each file its own X axis. Moving a curve then moves
only its axis, so axis labels and readouts keep showing the measured values. Drag an axis to shift it, use the mouse wheel on it to stretch it.

**Free choice of axes.** In every chart an axis can be the row number, any column, or two columns for date and time
that are combined into one timestamp.

**Aligning curves.** Drag curves in X and Y with the mouse. They snap at the measuring point you grab, at the first and last point,
and at similar peaks, valleys and corners; what counts and from what distance is set under "Optionen" next to "Verschieben". "Best-Fit" lays any number of
curves onto a reference curve, or all of them onto their common course so that none is favoured: shift in X and Y, optional scaling and drift removal, robust against outliers, for the whole curve or
just the visible part. The preview is live and shows the remaining deviation. Offsets can also be typed in.
A part you have zoomed in on stays in view while you fit, zero or filter. An applied best fit is listed under "Vorverarbeitung" and can be deleted there.
Zero offset and best fit take priority over dragging: they put a curve moved by hand back in place first (cancelling the best fit brings the move back). The button "Rückgängig" next to "Verschieben" undoes all moves at once; Ctrl+Z and Ctrl+Y go step by step.

**Preprocessing.** Zero offset, moving average, median, exponential smoothing, Savitzky-Golay, outlier removal, low-pass,
high-pass, band-pass and band-stop without phase shift, RMS, scaling, normalising, detrending, derivative, integral.
The original values stay unchanged; the result can be added as a new column.
For the zero offset, drag frames around the values that should average zero, or click single points in the chart.
Zero offset and best fit work together: with "Nullabgleich halten", zeroed curves stay at their zero and only move in X.
The best-fit window can also add the zero offset for you, at the start of each curve or at the visible part.

**Heatmap and 3D.** For line scanners with one row per profile, including extra columns such as
`Datum;Uhrzeit;Counter;Y;P0;…;P2048`: Z columns and Y are detected and uneven feed is corrected.
The Z range can also be given like in a spreadsheet (`V22:AM500`) or taken from the selection in the table.
X and Y can each be taken from a column; point lists (`X;Y;Z`) work as well. Zooming in loads the original values.
Dropouts such as −999 are detected and can be hidden. Plane levelling and profile sections are included. The 3D view turns around the point you click.

**Is anything hidden?** A bar below every plot states how many profiles or points are shown, how many lie outside the view, and how many are
combined into one line of the image. It turns green as soon as each profile is drawn individually. A table lists rows and columns: total, inside and outside the view,
still missing, and how many share one point of the image. "Alle Profile laden"
uses the finest 3D mesh and shows the largest deviation instead of the mean (minimum, maximum and mean can be chosen as well), so that a single spike among a million profiles stays visible.

**Always responsive.** Long calculations run in the background. A message on the view names the current step and shows progress and, where
possible, the remaining time. Esc cancels it. The status bar shows the load of the PC and the program, memory, and how much of the file
is in RAM; a click names the likely reason if something is slow.

**Outliers and smoothing in heatmap and 3D.** Outlier removal offers Hampel (moving median), MAD, standard deviation,
interquartile range and jump height, with threshold, direction, smallest deviation and the kind of replacement. A preview shows
the affected points of a profile and can jump to the strongest deviation in the file. Settings take effect with "Anwenden" and are
undone with "Nicht anwenden". Mean, Gaussian, median, Savitzky-Golay, low-pass,
high-pass and band-pass can be combined, each with its own size in X and Y.

## Performance

Measured on the development machine with version 0.4.4 (saving and outlier removal: earlier versions) and 2050 × 1,000,000 values (14.3 GB). The file was already
in the Windows file cache; when a file is opened for the first time, the drive is the limit.

| | Time |
|---|---|
| First rows visible | 41 ms |
| All rows indexed | 1.2 s |
| Reading one column (1 million values) | 0.21 s |
| Searching the whole file / after a replacement in all cells | 0.2 s / 0.9 s |
| Sum / median of every column | 1.8 s / 10 s |
| Heatmap: first preview / all 2 billion values | 12 ms / 2.0 s |
| Heatmap with outliers removed (Hampel) from all 2 billion values | 9.2 s |
| Saving after changing single cells and rows | 8 s |
| Saving after deleting a column | 15 s |

## Building

Requires [Rust](https://rustup.rs) and the Visual Studio Build Tools (C++).

```powershell
cargo build --release
cargo test --release
cargo run --release --example testdaten -- testdaten 20000
```

To publish a new version, raise `version` in `Cargo.toml`, commit, and push a matching tag (`v0.4.0`).
GitHub Actions then builds all three variants, and installed copies offer the update.

To sign the program and installer, add two repository secrets: `SIGN_PFX` with a code signing certificate (PFX file, Base64
encoded) and `SIGN_PASSWORD` with its password. Releases are signed from then on; without them, nothing changes.

## License

[MIT](LICENSE)
