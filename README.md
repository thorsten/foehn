# Föhn

A small daemon that connects **Stiebel Eltron LWZ / Tecalor THZ** heat pumps to the rest of
the house. It talks to the service interface of the heat pump (USB / serial), and offers what it
reads as a **REST API** and over **MQTT**, including automatic discovery in **Home Assistant**.

Föhn is a single binary written in Rust, made for a Raspberry Pi. It also runs as a
[Home Assistant app](#home-assistant-app). Think of it as the THZ module
of [FHEM](https://fhem.de) without the rest of FHEM (and without Perl).

Website: <https://thorsten.github.io/foehn/>

*Föhn* is the warm wind that comes down from the Alps. The LWZ moves warm air through the house,
so the name was hard to resist. The crate and the binary are called `foehn`.

> **Status: 0.3, reading works on one real heat pump** (an LWZ 304 trend with firmware 5.09).
> Writing has not been tried on real hardware, and other models and firmware versions are
> untested. Protocol and register tables are ported from the FHEM module and tested against a
> simulator and the sample telegrams quoted in FHEM. Start read-only (the default) and compare
> the values with your display before you trust them.

## What it does

- Reads the registers of the heat pump on a schedule: temperatures, pumps, fans, energy counters,
  operating hours, fault list, all parameters, weekly programs.
- Register tables for the same firmware families as FHEM: `2.06`, `2.14`, `2.14j`, `4.39`,
  `5.39` and the two `technician` variants. In addition `5.09`: the `5.39` table, corrected where
  a real LWZ 304 trend with firmware 5.09 differs (the switch states in `sControl`).
- REST API to read values and write parameters.
- MQTT with Home Assistant discovery: sensors, binary sensors, and `number` / `select` / `text`
  entities for writable parameters, plus a `climate` and a `water_heater` entity.
- Connects through a serial port or through TCP (ser2net), reconnects on its own.
- Read-only unless you say otherwise.
- Built-in simulator (`port = "sim://"`) to try everything without touching the heat pump.

Not in 0.3: writing on the old `2.x` firmware (reading works), TLS for MQTT, a web interface.

## Install

On Raspberry Pi OS, Debian and Ubuntu, download the package from the releases page:

```sh
# 64-bit system; take the armhf package for a 32-bit one
wget https://github.com/thorsten/foehn/releases/download/v0.3.4/foehn_0.3.4-1_arm64.deb
sudo apt install ./foehn_0.3.4-1_arm64.deb
sudoedit /etc/foehn/config.toml               # adjust port and firmware
sudo systemctl start foehn
journalctl -u foehn -f
```

The package enables the service but does not start it, so nothing talks to the heat pump
before you have looked at the configuration.

Without a package: download the archive for your Pi, or build it yourself:

```sh
cargo build --release          # on the Pi itself, takes a while
sudo install target/release/foehn /usr/local/bin/
```

| Raspberry Pi                    | `uname -m` | archive                          |
|---------------------------------|------------|----------------------------------|
| 3 / 4 / 5, 64-bit system        | `aarch64`  | `aarch64-unknown-linux-musl`     |
| 2 / 3 / 4, 32-bit system        | `armv7l`   | `armv7-unknown-linux-musleabihf` |
| 1 / Zero                        | `armv6l`   | `arm-unknown-linux-musleabihf`   |

Then:

```sh
sudo mkdir -p /etc/foehn
sudo cp config.example.toml /etc/foehn/config.toml   # adjust port and firmware
sudo cp dist/foehn.service /etc/systemd/system/
sudo systemctl enable --now foehn
journalctl -u foehn -f
```

### Update

Download the package of the new version and install it over the old one. Your
`/etc/foehn/config.toml` stays as it is. If `apt` asks about the file, keep your version.

```sh
wget https://github.com/thorsten/foehn/releases/download/v0.3.4/foehn_0.3.4-1_arm64.deb
sudo apt install ./foehn_0.3.4-1_arm64.deb
sudo systemctl restart foehn
foehn --version
```

Without a package, download the new archive, unpack it and replace the binary:

```sh
sudo install foehn /usr/local/bin/
sudo systemctl restart foehn
```

The Home Assistant app shows an update under *Settings → Apps* as soon as a new version is out.

### Home Assistant app

If Home Assistant OS (or a supervised installation) runs on the machine the heat pump is
plugged into, Föhn can run as an app. No Raspberry Pi of its own, no shell:

1. Install the **Mosquitto broker** app and set up the **MQTT** integration.
2. Open *Settings → Apps* and go to the store. Under *⋮ → Repositories*, add
   `https://github.com/thorsten/foehn`, then install **Föhn**. Apps were called add-ons
   in older versions of Home Assistant.
3. In the configuration of the app, choose the serial port (the entry that starts with
   `/dev/serial/by-id/`, if there is one) and the firmware.
4. Start it. The heat pump shows up under *Settings → Devices & services → MQTT*.

The app asks Home Assistant for the MQTT broker and its password, so there is no
`config.toml` to write; its options are the settings described below. The REST API is on
port 8580 of the Home Assistant machine. Details are in [`addon/DOCS.md`](addon/DOCS.md).

The app runs on 64-bit ARM (Raspberry Pi 3 / 4 / 5) and on x86-64. Home Assistant builds
its image on your machine from the release binary of Föhn. With Home Assistant Container
there are no apps; run Föhn next to it as described above.

### Coming from FHEM

Only one program can use the serial port. Stop FHEM (or delete its THZ device) first.

Your FHEM configuration tells you what to put into `config.toml`:

```sh
grep -i thz /opt/fhem/fhem.cfg
# define Mythz THZ /dev/ttyUSB0@115200     ->  port = "/dev/ttyUSB0", baud = 115200
# attr Mythz firmware 5.39                 ->  firmware = "5.39"
# attr Mythz interval_sGlobal 300          ->  [poll.registers] sGlobal = 300
```

Without a `firmware` attribute FHEM uses `4.39`. Register names are the same as in FHEM. Block
registers are split into single values: FHEM's reading `sGlobal` with `outsideTemp: 3.2 ...` in
it becomes `sGlobal.outsideTemp`.

## First contact

Before starting the daemon, check that Föhn and the heat pump understand each other:

```sh
foehn -c /etc/foehn/config.toml get sFirmware    # should show your firmware version
foehn -c /etc/foehn/config.toml get sGlobal      # compare with the display
foehn -c /etc/foehn/config.toml list             # all registers of your firmware
foehn -c /etc/foehn/config.toml raw FB -vv       # raw answer, with every telegram logged
```

## Configuration

See [`config.example.toml`](config.example.toml), every option is explained there. The short
version:

```toml
[device]
port = "/dev/ttyUSB0"     # or "tcp://host:port", or "sim://"
firmware = "5.39"
read_only = true          # set to false to allow writing

[mqtt]
enabled = true
host = "homeassistant.local"
```

Registers the heat pump does not know (for example `sSol` without a solar system) are noticed on
the first read and dropped from polling.

## REST API

Default port is 8580.

| Request                                  | What it does                                         |
|------------------------------------------|------------------------------------------------------|
| `GET /api/v1/health`                     | Connection state and error counters (503 when the heat pump is unreachable) |
| `GET /api/v1/readings`                   | All current values, `?register=sGlobal` to filter    |
| `GET /api/v1/readings/{key}`             | One value, e.g. `sGlobal.outsideTemp`                |
| `GET /api/v1/registers`                  | All registers with range, unit and fields            |
| `GET /api/v1/registers/{name}`           | One register with its current values                 |
| `POST /api/v1/registers/{name}/refresh`  | Read the register now                                |
| `PUT /api/v1/registers/{name}`           | Write: `{"value": 21.5}`                             |
| `GET /api/v1/raw/{address}`              | Raw answer of a register address, e.g. `FB`          |

```sh
curl http://raspi:8580/api/v1/readings/sGlobal.outsideTemp
# {"key":"sGlobal.outsideTemp","register":"sGlobal","field":"outsideTemp","value":3.2,"unit":"°C","updated":"2026-12-26T19:11:52Z"}

curl -X PUT -H 'Content-Type: application/json' -d '{"value": 21.5}' \
     http://raspi:8580/api/v1/registers/p01RoomTempDayHC1
```

Writing needs `read_only = false`. If `api.token` (or the environment variable
`FOEHN_API_TOKEN`) is set, every request that talks to the heat pump (`PUT`, `refresh`, `raw`)
needs the header `Authorization: Bearer <token>`. With `read_only = false` Föhn refuses to start
without a token unless the API listens on `127.0.0.1` only. There is no TLS; keep the API
inside your own network.

Values to write look like in FHEM: numbers (`21.5`), mode names for `pOpMode` (`automatic`,
`standby`, `DAYmode`, `setback`, `DHWmode`, `manual`, `emergency`), time spans for weekly
programs (`06:00--22:00`, `n.a.--n.a.` to clear). Writing a `Mo-Fr`, `Sa-So` or `Mo-So` program
also writes the single days, as FHEM does.

## MQTT and Home Assistant

With `base_topic = "foehn"`:

| Topic                        | Content                                              |
|------------------------------|------------------------------------------------------|
| `foehn/status`               | `online` / `offline`                                 |
| `foehn/<register>`           | Value of a register with a single value              |
| `foehn/<register>/<field>`   | Value of a field of a block register                 |
| `foehn/<register>/set`       | Publish here to write                                |
| `foehn/error`                | Last failed write (JSON)                             |

Values are plain text (`3.2`, `ON` / `OFF`, `automatic`) and retained.

Home Assistant needs an MQTT broker (for example the Mosquitto app) and the MQTT integration.
The [app](#home-assistant-app) finds the broker on its own.
With `discovery = true` the heat pump then shows up as one device with all its entities. The
weekly programs and values of unknown meaning are announced disabled; enable what you need.
With `read_only = true` parameters appear as sensors instead of controls.

On firmware `4.39`, `5.09` and `5.39` two entities combine several values into one card:

- **Heating** (`climate`): inside temperature, the day setpoint of heating circuit 1
  (`p01RoomTempDayHC1`) and the operating mode. `off` is `standby`, `auto` is `automatic`,
  `heat` is `DAYmode`. The other operating modes are presets (only with
  `read_only = false`).
- **Hot water** (`water_heater`): tank temperature and the day setpoint (`p04DHWsetDayTemp`).

The operating mode belongs to the whole heat pump. Switching **Hot water** to `off` puts the
heat pump into `standby`, and that stops the heating as well.

## How it works

```
 heat pump ──serial──► link ──► device task ──► store ──► REST API
                     (framing,  (one request      │
                      handshake) at a time,       └────► MQTT ──► Home Assistant
                                 poll schedule)
```

- `frame.rs`, `link.rs`: the wire protocol (checksum, escaping, handshake).
- `registers.rs`, `codec.rs`: which registers exist per firmware and how to decode them.
  The tables are in `data/thz-registers.json`.
- `device.rs`: the only task that talks to the heat pump. Polls, executes commands, reconnects.
- `sim.rs`: a pretend heat pump for tests and for trying things out.
- `addon/`: the Home Assistant app. `run.sh` turns the app options into a configuration
  file and starts Föhn; `repository.yaml` makes this repository an app repository.

To update the register tables after a change in FHEM:

```sh
perl tools/extract_tables.pl /path/to/00_THZ.pm > data/thz-registers.json
```

## Development

A pre-commit hook runs the CI checks (`cargo fmt --check`, `cargo clippy`, `cargo test`) on
exactly what is being committed. Enable it once per clone:

```sh
git config core.hooksPath .githooks
```

## Credits and license

The protocol knowledge and the register tables come from the FHEM module `00_THZ.pm` by immi
and the FHEM community, which in turn builds on [Robert Penz' analysis](http://robert.penz.name/heat-pump-lwz/) of the LWZ protocol.
Because Föhn is derived from that work, it is licensed under the same terms: 
**GPL-2.0-or-later**, see [LICENSE](LICENSE).

Föhn is not affiliated with Stiebel Eltron or Tecalor. Use it at your own risk: writing wrong
values to a heating system can be expensive and uncomfortable.

Created with the help of [Claude Code](https://claude.com/claude-code).

© 2026 Thorsten Rinne
