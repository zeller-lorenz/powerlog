# PowerLog

Windows-Dienst, der jeden kurzen Druck auf den Power-Button des PCs mit Datum und Uhrzeit protokolliert. Er läuft im Hintergrund, auch bei gesperrtem Bildschirm, und braucht keinen eigenen Treiber.

```text
Nr Datum      Uhrzeit
-- -----      -------
 1 2026-12-25 12:56:32.730
 2 2026-12-25 12:56:34.502
 3 2026-12-25 12:56:36.227
```

> **Getestet auf genau einem PC** (Windows 11, Build 26300.10251): 16 von 16 Drücken erkannt. PowerLog nutzt ein internes Windows-Ereignis, für das es keine Zusage von Microsoft gibt. Prüfe es deshalb nach der Installation und nach Windows-Updates am eigenen Taster.

## Voraussetzungen

- Windows 11 (x64)
- Administratorrechte für Installation und Deinstallation
- Netzschalter auf **„Nichts unternehmen“**: Systemsteuerung → Energieoptionen → „Auswählen, was beim Drücken des Netzschalters geschehen soll“. Bei Laptops auch für den Akkubetrieb einstellen.

PowerLog ändert diese Einstellung nicht selbst. Mit anderen Einstellungen ist es nicht getestet.

## Installieren

1. `powerlog.exe` von der [Release-Seite](https://github.com/zeller-lorenz/powerlog/releases/latest) herunterladen oder [selbst bauen](#selbst-bauen). Die EXE ist nicht signiert, Windows kann deshalb beim Start warnen.
2. PowerShell **als Administrator** öffnen und in den Ordner mit der Datei wechseln, zum Beispiel:

   ```powershell
   cd "$HOME\Downloads"
   .\powerlog.exe install
   ```

3. Ein paar Mal kurz auf den Power-Button drücken, 5 Sekunden warten und prüfen:

   ```powershell
   & "C:\Program Files\PowerLog\powerlog.exe" status
   ```

   Bei „Letzter Druck“ muss die Uhrzeit des letzten Drucks stehen.

Der Dienst startet ab jetzt automatisch mit Windows. Die heruntergeladene Datei wird nicht mehr gebraucht. Für ein Update einfach die neue Version genauso installieren.

**Taster immer nur kurz antippen.** Etwa 4 Sekunden Halten schaltet den PC hart aus.

## Tastendrücke als Tabelle anzeigen

Dafür sind keine Administratorrechte nötig:

```powershell
Get-Content "C:\ProgramData\PowerLog\events.jsonl" | ForEach-Object {
  if ($_ -match '"nr":(\d+),"time":"([\d-]+)T([\d:.]+)') {
    [pscustomobject]@{ Nr = [int]$Matches[1]; Datum = $Matches[2]; Uhrzeit = $Matches[3] }
  }
} | Format-Table -AutoSize
```

**Als CSV für Excel:** `Format-Table -AutoSize` in der letzten Zeile ersetzen durch

```powershell
Export-Csv "$HOME\Desktop\powerlog.csv" -Delimiter ";" -Encoding utf8 -NoTypeInformation
```

**Live mitlesen** (beenden mit Strg+C):

```powershell
Get-Content "C:\ProgramData\PowerLog\events.jsonl" -Tail 10 -Wait
```

Ein Druck erscheint bis zu etwa einer Sekunde verzögert. Die gespeicherte Uhrzeit ist trotzdem die des Ereignisses.

Alle Protokolle liegen in `C:\ProgramData\PowerLog`:

| Datei | Inhalt |
|---|---|
| `events.jsonl` | Tastendrücke, eine Zeile pro Druck |
| `dienst.jsonl` | Start und Stopp des Dienstes, Fehler, verlorene Ereignisse |
| `unbekannt.jsonl` | ähnliche Ereignisse, die nicht als Druck gezählt wurden |

## Deinstallieren

PowerShell **als Administrator**:

```powershell
& "C:\Program Files\PowerLog\powerlog.exe" uninstall
Remove-Item -Recurse "C:\Program Files\PowerLog"
```

Die Protokolle bleiben erhalten. Wer sie auch löschen will (nicht rückgängig zu machen):

```powershell
Remove-Item -Recurse "C:\ProgramData\PowerLog"
```

Danach bei Bedarf den Netzschalter wieder auf die alte Einstellung stellen.

## Es werden keine Drücke erkannt?

1. `status` ausführen und die Warnungen lesen.
2. Prüfen, ob der Netzschalter auf „Nichts unternehmen“ steht.
3. Den geführten Test starten (als Administrator, etwa 6 Minuten):

   ```powershell
   & "C:\Program Files\PowerLog\powerlog.exe" diagnose
   ```

   Er zeigt, ob und wie dieser PC den Tastendruck meldet. Manche Geräte melden ihn anders, dort funktioniert PowerLog nicht.

## Grenzen

- Nicht erfasst werden Drücke, während der PC aus, im Standby oder abgestürzt ist.
- Fällt direkt nach einem Druck der Strom aus, kann der Eintrag dafür fehlen.
- Das Ereignis nennt den Taster nicht. Eine andere Taste oder Windows-Funktion mit demselben Muster würde mitgezählt.

## Selbst bauen

Benötigt [Rust](https://rustup.rs) (MSVC) und die Visual Studio C++ Build Tools:

```powershell
git clone https://github.com/zeller-lorenz/powerlog
cd powerlog
cargo build --release
```

Ergebnis: `target\release\powerlog.exe`

Technische Einzelheiten: [docs/technical.md](docs/technical.md) (Englisch)

## Lizenz

[MIT](LICENSE)
