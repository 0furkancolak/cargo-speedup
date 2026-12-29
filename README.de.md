<div align="center">

<img src="assets/logo/logo.svg" width="112" alt="">

<h1>Cargo Speedup</h1>

Verkürzt erneute Builds in Rust-Projekten mit vielen Crates. Kann eine Änderung die anderen Crates nicht betreffen, werden sie nicht neu kompiliert.

[Website (Englisch)](https://cargo-speedup.nafru.com/en/) | [Download](https://github.com/0furkancolak/cargo-speedup/releases/latest) | [Sponsern](https://github.com/sponsors/nafrucom)

[English](README.md) | [Türkçe](README.tr.md) | Deutsch

[![Version](https://img.shields.io/github/v/release/0furkancolak/cargo-speedup)](https://github.com/0furkancolak/cargo-speedup/releases/latest)
[![CI](https://github.com/0furkancolak/cargo-speedup/actions/workflows/ci.yml/badge.svg)](https://github.com/0furkancolak/cargo-speedup/actions/workflows/ci.yml)
[![Lizenz](https://img.shields.io/badge/Lizenz-Apache--2.0-blue)](LICENSE)

</div>

![cargo speedup build mit --explain kompiliert die geänderte Crate, baut das Programm und überspringt fünf Crates, jeweils mit Grund](docs/ekran.png)

> [!IMPORTANT]
> Für Releases und in der CI bleibt das normale `cargo build` die richtige Wahl.

## Warum

Sie ändern eine Zeile in einer Funktion. Cargo kompiliert danach jede Crate neu, die davon abhängt, obwohl die meisten nur die Signatur dieser Funktion sehen. In einem Projekt mit vielen Crates warten Sie auf Arbeit, die nichts ändert.

Cargo Speedup vergleicht den alten und den neuen Quellcode. Kann keine andere Crate die Änderung sehen, kompiliert es die geänderte Crate, linkt das Programm und lässt den Rest in Ruhe. Außerdem misst es auf Wunsch Build-Einstellungen in Ihrem Projekt und empfiehlt die, die helfen.

## Funktionen

- **Dieselben Befehle.** Bei `build`, `check`, `run` und `test` schreiben Sie `cargo speedup` statt `cargo`. Stabiles Rust genügt.
- **Es nennt den Grund.** `--explain` zeigt, was kompiliert und was übersprungen wurde, jeweils mit Begründung.
- **Im Zweifel vollständig.** Was sich nicht beurteilen lässt, gilt als sichtbar, und die abhängigen Crates werden kompiliert.
- **Es misst Einstellungen.** `cargo speedup` probiert Debug-Informationen, Linker und mehr an einer Kopie Ihres Projekts aus.
- **Keine Zufallstreffer.** Die beste Kombination wird ein zweites Mal gemessen. Wiederholt sich der Gewinn nicht, wird nichts empfohlen.
- **Ein anderer Rechner kann kompilieren.** Mit `--remote` kompiliert ein Server, den Sie über SSH erreichen, und Ihr Rechner linkt und startet das Programm.
- **Ihre Dateien bleiben unverändert.** Einstellungen werden erst mit `cargo speedup apply` geschrieben.

## Ergebnisse

rust-analyzer unter Linux mit 4 Kernen und Rust 1.101, `cargo build --bin rust-analyzer`, Median aus 3 Läufen:

| Änderung | `cargo build` | `cargo speedup build` | Gewinn |
| --- | --- | --- | --- |
| `syntax`: ein Funktionsrumpf | 18,1 s | 3,1 s | 83 % |
| `syntax`: eine neue private Funktion | 17,2 s | 2,8 s | 84 % |
| `base-db`: ein Funktionsrumpf | 15,7 s | 2,1 s | 87 % |
| `hir-ty`, die größte Crate: ein Funktionsrumpf | 12,9 s | 6,8 s | 48 % |

**Es hilft nicht bei jeder Änderung.** Über 16 echte Commits hintereinander sank die Gesamtzeit von 436 auf 407 Sekunden, also um 7 %, weil die meisten tatsächlich eine gemeinsame Schnittstelle ändern. Der Unterschied zeigt sich bei kleinen Schritten aus Ändern, Bauen und Ausprobieren. Bei nur einer Crate ist kein Gewinn zu erwarten. Die Rohdaten liegen in [bench/results](bench/results).

## Installation

Sie brauchen Rust mit `cargo`. Nach der Installation funktioniert `cargo speedup` in jedem Projekt.

**macOS und Linux** mit [Homebrew](https://brew.sh):

```sh
brew install 0furkancolak/tap/cargo-speedup
```

**Windows** mit [Scoop](https://scoop.sh):

```powershell
scoop bucket add 0furkancolak https://github.com/0furkancolak/scoop-bucket
scoop install cargo-speedup
```

**Installationsprogramme und Archive** finden Sie auf [der Seite der neuesten Version](https://github.com/0furkancolak/cargo-speedup/releases/latest):

| System | Datei |
| --- | --- |
| Windows (x86_64) | `-setup.exe`, installiert nur für Ihr Benutzerkonto und trägt das Programm in `PATH` ein |
| Debian und Ubuntu (x86_64) | `.deb` |
| Andere Linux-Systeme (x86_64) | `.tar.gz` |

Das Mac-Paket ist signiert und von Apple beglaubigt. Die Windows-Dateien sind nicht signiert, deshalb warnt Windows, wenn Sie eine von Hand heruntergeladene Datei öffnen. Ob ein Download unbeschädigt ist, können Sie mit der Datei `SHA256SUMS` auf derselben Seite prüfen.

**Aus dem Quellcode** mit Rust 1.89 oder neuer:

```sh
git clone https://github.com/0furkancolak/cargo-speedup
cd cargo-speedup
cargo install --locked --path .
```

## Schnellstart

```sh
cargo speedup build             # bauen, aber Crates ohne sichtbare Änderung überspringen
cargo speedup build --explain   # zusätzlich zeigen, was warum übersprungen wurde
cargo speedup test              # dasselbe für Tests
cargo speedup                   # Build-Einstellungen messen, dauert einige Minuten
cargo speedup apply             # die gemessenen Einstellungen ins Projekt schreiben
```

Ohne eigenes Projekt können Sie `./demo.sh` in einer Kopie dieses Repositorys starten. Das Skript legt einen kleinen Workspace an, baut ihn viermal mit beiden Befehlen und vergleicht die Programme.

## Auf einem anderen Rechner bauen

```sh
cargo speedup run --remote myserver   # ein Name aus ~/.ssh/config
```

Der Server kompiliert, Ihr Rechner linkt und startet das Programm. Das geht mit `build`, `check`, `run` und `test` zwischen Rechnern mit Linux und macOS. Mit `--run-there` laufen auch Programme und Tests auf dem Server.

Das nimmt Ihrem Rechner die Last des Kompilierens ab. Schneller ist es nur, wenn der Server deutlich schneller ist als Ihr Rechner oder Ihr Rechner gerade ausgelastet ist. Mit ripgrep, einem Apple M4 und einem älteren Server mit 8 Threads war der Mac allein schneller: 10,0 s statt 33,2 s beim ersten Build und etwa 1 s statt 3,4 s nach einer Änderung.

Der Server braucht einen SSH-Zugang mit Schlüssel, `rsync`, einen C-Compiler, dieselbe Rust-Version und dieselbe Version von cargo-speedup. Das Programm installiert dort nichts. Fehlt etwas, sagt es, wie es sich installieren lässt. Das Projekt muss in einem Git-Repository liegen.

> [!WARNING]
> Der Server führt Ihre Build-Skripte und Proc-Macros aus, und was er zurückschickt, läuft auf Ihrem Rechner. Verwenden Sie nur einen Server, dem Sie so sehr vertrauen wie Ihrem eigenen Rechner.

Die Optionen, Beispiele für Tailscale, WireGuard und Cloudflare Tunnel und alle Messwerte stehen in der [englischen Referenz](docs/usage.md#building-on-another-machine).

## Grenzen

- Für Releases und in der CI ist das normale `cargo build` richtig.
- Ein Makroaufruf in einem Funktionsrumpf kann ein `impl` erzeugen, das andere Crates sehen. Ist das am Aufruf nicht erkennbar, kann die Änderung übersehen werden. Wirkt etwas merkwürdig, vergleichen Sie mit `cargo build`.
- In übersprungenen Crates können Zeilennummern in Panics und Debug-Informationen von generischem und Inline-Code bis zum nächsten vollständigen Build veraltet sein.
- Vollständig arbeitet es nur bei Crates mit `opt-level = 0`. Abhängigkeiten außerhalb des Workspace bleiben unberührt.
- Nutzt ein Proc-Macro die geänderte Crate, werden die Crates mit diesem Makro möglicherweise neu kompiliert. Unter macOS und Windows geschieht das immer.
- Es lässt sich nicht mit `RUSTC_WORKSPACE_WRAPPER` kombinieren. Im Wechsel mit dem normalen `cargo build` werden Workspace-Crates doppelt kompiliert.
- Builds auf einem anderen Rechner gehen nur mit stabilem Rust und dem Dev-Profil. Von Git ignorierte Dateien werden nicht gesendet, Git-Submodule nicht unterstützt. Doc-Tests laufen nur mit `--run-there`. Baut ein Linux-Server für einen Mac, brauchen Crates mit C-Code dort Zig. Für ein Linux-Programm auf einem Server mit anderer Plattform brauchen sie dort einen C-Cross-Compiler. Umgebungsvariablen werden nicht an den Server weitergegeben. Mehr dazu in den [Grenzen dieser Builds](docs/usage.md#limits-of-remote-builds).
- Die Zeiten unter [Ergebnisse](#ergebnisse) stammen von Linux.

Einzelheiten stehen in der [vollständigen Liste](docs/usage.md#limits-of-skipping). Auch das Messen hat [eigene Grenzen](docs/usage.md#limits-of-measuring).

## Dokumentation

- [Referenz auf Englisch](docs/usage.md): wie entschieden wird, Bauen auf einem anderen Rechner, alle Optionen und Einstellungen, das Messverfahren, Tests und Benchmarks. Eine deutsche Fassung gibt es nicht.
- [Änderungen](CHANGELOG.md) (Englisch)
- [Sicherheit](SECURITY.md) (Englisch)

## Mitmachen

Fehler und Ideen können Sie als [Issue](https://github.com/0furkancolak/cargo-speedup/issues) melden. Am nützlichsten ist ein Build, der sich von `cargo build` unterscheidet. Bevor Sie eine Änderung einreichen, sollten `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` und `cargo test --locked` fehlerfrei durchlaufen. Sicherheitslücken gehören nicht in ein öffentliches Issue. Wie Sie sie vertraulich melden, steht in [SECURITY.md](SECURITY.md).

## Unterstützen

Cargo Speedup ist kostenlos. Wenn Ihnen das Programm hilft, können Sie die Arbeit über [GitHub Sponsors](https://github.com/sponsors/nafrucom) unterstützen. Alle Funktionen bleiben in jedem Fall kostenlos.

## Lizenz

[Apache-2.0](LICENSE). Die Lizenzen der enthaltenen Bibliotheken stehen in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).

Entwickelt von [Nafru](https://nafru.com). Für alles andere gibt es die [Kontaktseite](https://nafru.com/de/kontakt).
