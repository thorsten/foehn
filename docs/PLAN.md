# Plan: Föhn

Stand: 26.12.2026, Version 0.1.0

## Ziel

Die alte FHEM-Installation auf dem Raspi ablösen. Übrig bleibt genau das, was davon gebraucht
wird: das LWZ-Modul (in FHEM heißt es `THZ`), als eigenständiger Dienst in Rust, mit REST-API
und MQTT für Home Assistant. Open Source.

Bewusst nicht Ziel: ein allgemeines Hausautomations-Framework. Föhn kann eine Sache.

## Name

**Föhn** (Crate und Binary: `foehn`). Der warme Fallwind aus den Alpen; die LWZ schiebt warme
Luft durchs Haus. Kurz, tippbar, auf crates.io frei (geprüft am 26.12.2026). Auf GitHub gibt es
andere Projekte namens „foehn“ (ein MeteoSwiss-Downloader, ein WordPress-Framework), aber nichts
im Bereich Heizung oder Smart Home.

Alternativen, falls er nicht gefällt: **Zunder**, **Lüfterl**.

## Lizenz

GPL-2.0-or-later. Die Registertabellen und das Protokollwissen stammen aus dem FHEM-Modul
`00_THZ.pm`, das unter GPL v2 oder später steht. Ein Port davon ist ein abgeleitetes Werk, MIT
oder Apache kommen deshalb nicht in Frage, solange die Tabellen aus FHEM übernommen sind.
(Keine Rechtsberatung.)

## Architektur

```
Wärmepumpe ──USB/seriell──► link ──► device ──► store ──► REST (axum)
                                                   └────► MQTT (rumqttc) ──► Home Assistant
```

| Baustein        | Aufgabe                                                                    |
|-----------------|----------------------------------------------------------------------------|
| `frame`, `link` | Telegramme: Prüfsumme, Escaping, Handshake (02 / 10 / 10 02 / 10)          |
| `registers`     | Registertabellen je Firmware, aus FHEM extrahiert (`data/thz-registers.json`) |
| `codec`         | Bytes in Werte und zurück                                                  |
| `device`        | Der eine Task, der mit der Pumpe spricht: Polling, Befehle, Reconnect      |
| `store`         | Letzter Stand aller Werte                                                  |
| `api`, `mqtt`   | Nach außen                                                                 |
| `sim`           | Simulierte Wärmepumpe für Tests und zum Ausprobieren                       |

Entscheidungen:

- **Tabellen als Daten, nicht als Code.** Ein kleines Perl-Skript zieht die Hashes aus
  `00_THZ.pm` in eine JSON-Datei. Ändert sich FHEM, wird die Datei neu erzeugt. Die CI warnt,
  wenn FHEM und die Datei auseinanderlaufen.
- **Ein Task besitzt die Schnittstelle.** Auf der Leitung darf immer nur ein Telegramm
  unterwegs sein. REST und MQTT schicken Befehle an diesen Task.
- **Standardmäßig nur lesen.** Schreiben muss in der Konfiguration erlaubt werden.
- **Blockregister werden in Einzelwerte zerlegt** (`sGlobal.outsideTemp`), damit Home Assistant
  ohne Templates auskommt.
- **Statische Binaries (musl)**, damit sie auch auf einem alten Raspberry Pi OS laufen.

## Phasen

### Phase 0: Grundgerüst (erledigt)

- Protokoll, Registertabellen aller FHEM-Firmwarestände, Lesen und Schreiben (4.39 / 5.39)
- Polling mit Intervallen je Kategorie, Reconnect, Erkennen nicht vorhandener Register
- REST-API, MQTT mit Home-Assistant-Discovery
- Simulator, 29 Tests, CI- und Release-Workflow, systemd-Unit, README

Geprüft: gegen den Simulator und gegen die Beispieltelegramme aus dem FHEM-Quelltext.
**Nicht geprüft: echte Hardware und der Cross-Build für den Pi.**

### Phase 1: Erstkontakt mit der echten Pumpe (nur lesen)

1. In FHEM nachsehen: `grep -i thz /opt/fhem/fhem.cfg` liefert Port, Baudrate und Firmware.
2. FHEM stoppen (`sudo systemctl stop fhem`), die Schnittstelle kann nur einer benutzen.
3. Binary auf den Pi, `config.toml` mit `read_only = true`.
4. `foehn get sFirmware`, dann `foehn get sGlobal`. Bei Problemen `-vv`, das zeigt jedes
   Telegramm.
5. Werte mit dem Display der Pumpe vergleichen, vor allem Temperaturen und die Zählerstände.

Risiko: Timing. FHEM hat über die Jahre viele Wartezeiten angesammelt. Die wichtigsten sind
übernommen, die Timeouts sind einstellbar (`timeout_ms`, `request_gap_ms`). Wenn es hakt, dann
am wahrscheinlichsten hier.

### Phase 2: Dauerbetrieb und Home Assistant

1. systemd-Dienst einrichten, ein paar Tage laufen lassen, `/api/v1/health` beobachten
   (Fehlerzähler, nicht unterstützte Register).
2. MQTT einschalten, in Home Assistant die Entitäten prüfen und die benötigten aktivieren.
3. Polling-Intervalle anpassen.
4. FHEM endgültig abschalten.

### Phase 3: Schreiben

1. `read_only = false`, zuerst etwas Harmloses setzen (z. B. `p01RoomTempDayHC1` um 0,5 °C)
   und am Display gegenprüfen.
2. Betriebsart (`pOpMode`) und ein Zeitprogramm testen.
3. Token für die REST-API setzen.

### Phase 4: Veröffentlichen

1. Repository `thorsten/foehn` anlegen, pushen, CI grün bekommen.
2. Tag `v0.1.0` setzen, der Release-Workflow baut die Binaries für die Pi-Varianten.
3. Hinweis im FHEM-Forum (THZ-Thread): Dank an immi und die Community, Verweis auf die Herkunft.
4. Optional `cargo publish`.

### Phase 5: Ausbau (nach Bedarf)

- Schreiben für Firmware 2.x (Blockregister: lesen, ändern, zurückschreiben)
- `/metrics` für Prometheus, Server-Sent Events für Live-Werte
- TLS für MQTT
- Parameter-Backup (wie `zBackupParameters` in FHEM)
- Docker-Image (das Home-Assistant-Add-on gibt es seit 0.2 in `addon/`)
- Eigene Registertabellen per Konfigurationsdatei, für Firmwarestände, die FHEM nicht kennt

## Offene Fragen

- Welche Firmware hat die Pumpe genau? Die Beispielkonfiguration nimmt `5.39` an.
- Hängt der Pi per USB direkt an der Pumpe oder über ser2net? Beides wird unterstützt.
- Wie alt ist das System auf dem Pi (`uname -m`)? Danach richtet sich das Binary.
