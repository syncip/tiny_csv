# tiny_csv

Schnelles Windows-Programm für Messdaten im CSV-Format: ansehen, bearbeiten, auswerten.
Von 10 Spalten × 30.000 Zeilen bis zu Linienscanner-Daten mit 2050 Spalten × 1.000.000 Zeilen (14 GB).

**[Herunterladen](https://github.com/syncip/tiny_csv/releases/latest)**

| Datei | Wofür |
|---|---|
| `tiny_csv-win-Setup.exe` | Installation ohne Administratorrechte, aktualisiert sich selbst |
| `tiny_csv-win-Portable.zip` | Entpacken und starten. Einstellungen bleiben im Ordner, Updates sind möglich |
| `tiny_csv.exe` | Einzelne Datei ohne Installation und ohne Updates |

Die Dateien sind nicht signiert. Windows SmartScreen kann deshalb beim ersten Start warnen
(„Weitere Informationen“ → „Trotzdem ausführen“). Auf Firmenrechnern kann eine Richtlinie den Start verhindern.

![Heatmap einer Scannerdatei mit Y aus dem Weggeber](docs/heatmap.png)
![Dieselben Daten in 3D](docs/3d.png)
![Zwei Versuche mit Nullabgleich und Tiefpass](docs/diagramm.png)
![Tabelle mit Metadaten, Kopf- und Einheitenzeile](docs/tabelle.png)

*Alle Bilder zeigen künstlich erzeugte Daten.*

## Funktionen

**Einlesen.** Trennzeichen, Dezimalpunkt oder -komma, Kodierung (UTF-8, ANSI, UTF-16), Metadaten,
Kopfzeile, Einheitenzeile und Datenbeginn werden erkannt. Korrigieren lässt sich alles über das Format-Feld
unten links oder per Rechtsklick auf eine Zeile.

**Bearbeiten.** Zellen und Überschriften ändern, Zeilen und Spalten einfügen oder löschen, Spalten berechnen
(`([Kraft] - 1,5) * 9,81`), suchen und ersetzen, rückgängig machen. Das geht auch bei Dateien, die größer als der
Arbeitsspeicher sind. Unveränderte Zeilen werden beim Speichern Byte für Byte übernommen.

**Diagramme.** Linie, Punkte, Balken und Histogramm, mehrere Dateien in einem Bild, auf Wunsch getrennt nach Einheit.

**Achsen frei wählen.** In jedem Diagramm kommt eine Achse aus der laufenden Nummer, aus einer beliebigen Spalte oder aus
zwei Spalten für Datum und Uhrzeit, die zu einem Zeitstempel verbunden werden. Wird ein Datum nicht als solches erkannt
(`20261231`, `080509`, Excel-Tageszahl, Unix-Zeit), lässt sich der Typ per Rechtsklick → „Spaltentyp“ festlegen.

**Kurven ausrichten.** „Kurven verschieben“ einschalten oder Umschalt halten und die Kurve mit der Maus in X und Y ziehen.
Alternativ ΔX/ΔY eintippen oder automatisch an einer anderen Kurve ausrichten lassen.

**Vorverarbeitung.** Nullabgleich (erste n Werte, X-Bereich, …), gleitender Mittelwert, Median, Savitzky-Golay,
Tief-, Hoch- und Bandpass ohne Phasenverschiebung, Skalierung, Trend entfernen, Ableitung, Integral.
Das Ergebnis lässt sich als neue Spalte übernehmen; die Originalwerte bleiben sonst unverändert.

**Heatmap und 3D.** Für Linienscanner mit einer Zeile je Profil, auch mit Zusatzspalten wie
`Datum;Uhrzeit;Counter;Y;P0;…;P2048`: Z-Spalten und Y werden erkannt, ungleichmäßiger Vorschub wird entzerrt.
X und Y lassen sich unabhängig voneinander einer Spalte zuordnen; Punktlisten (`X;Y;Z`) gehen ebenso. Beim Hineinzoomen werden die Originalwerte nachgeladen.
Aussetzer wie −999 werden erkannt und lassen sich ausblenden. Dazu Ebenenabgleich und Profilschnitte.

## Messwerte

Gemessen auf dem Entwicklungsrechner mit 2050 × 1.000.000 Werten (14,3 GB). Die Datei lag dabei vermutlich schon im
Windows-Dateicache; beim ersten Öffnen begrenzt das Laufwerk.

| | Zeit |
|---|---|
| Erste Zeilen sichtbar | 21 ms |
| Alle Zeilen indiziert | 2,1 s |
| Eine Spalte lesen (1 Mio. Werte) | 0,24 s |
| Heatmap: erste Vorschau / alle 2 Mrd. Werte | 20 ms / 4,1 s |
| Speichern nach Änderung einzelner Zellen und Zeilen | 8 s |
| Speichern nach Löschen einer Spalte | 15 s |

## Selbst bauen

Benötigt [Rust](https://rustup.rs) und die Visual Studio Build Tools (C++).

```powershell
cargo build --release
cargo test --release
cargo run --release --example testdaten -- testdaten 20000
```

Neue Version veröffentlichen: `version` in `Cargo.toml` erhöhen, committen und einen passenden Tag (`v0.2.0`) pushen.
GitHub Actions baut dann alle drei Varianten, und installierte Programme bieten das Update an.

## Lizenz

[MIT](LICENSE)
