# Föhn

Föhn talks to the service interface of a Stiebel Eltron LWZ / Tecalor THZ heat pump and
publishes what it reads over MQTT. Home Assistant picks the values up on its own.

> Föhn 0.3 reads from one real heat pump so far (an LWZ 304 trend with firmware 5.09, as a
> system service on a Raspberry Pi). Writing is not yet tried on real hardware. It only reads
> until you allow more. Compare a few values with the display before you trust them.

## Before you start

1. Connect the service interface of the heat pump to the machine Home Assistant runs on,
   with a USB cable or a USB serial adapter.
2. Install the **Mosquitto broker** app and set up the **MQTT** integration. Föhn asks
   Home Assistant for the broker and its password; there is nothing to configure.
3. Only one program can use the serial port. If FHEM reads the heat pump today, stop it or
   delete its THZ device first.

## Configuration

Two options have to be set, the rest has sensible defaults:

- **Serial port**: choose the adapter from the list. Take the entry that starts with
  `/dev/serial/by-id/` when there is one: it stays the same when you plug in other USB
  devices, `/dev/ttyUSB0` may not.
- **Firmware**: the register table to use, the same values as the FHEM attribute `firmware`.
  FHEM uses `4.39` when the attribute is not set. `5.09` is not in FHEM: choose it when the
  heat pump itself reports software version 5.09.

Then start the app and look at its log. After a few seconds the heat pump appears under
*Settings → Devices & services → MQTT*.

Weekly programs and values of unknown meaning are announced disabled; enable what you need.

### Writing

With **Read only** on, parameters appear as sensors. Turn it off to get controls for them.
Writing also opens the REST API for writing, so the app then asks for an **API token**.

### Other options

| Option                       | What it does                                                        |
|------------------------------|---------------------------------------------------------------------|
| Other port                   | `tcp://host:port` for a ser2net bridge, `sim://` for the simulator. Wins over the serial port. |
| MQTT broker, port, user, password | A broker of your own instead of the one Home Assistant uses.   |
| MQTT topic, device name      | Where the values are published, and what the device is called.      |
| Baud rate                    | `115200`, unless your FHEM configuration says something else.       |
| Timeout, pause between requests | Timing of the serial protocol, in milliseconds.                  |
| Intervals                    | How often each group of registers is read, in seconds. `0` reads once after connecting. |
| Registers not to read        | For example `sSol` without a solar system.                          |
| Intervals per register       | Overrides for single registers: `name: sGlobal`, `seconds: 30`.     |
| Log level                    | `trace` logs every telegram.                                        |

Try the app without a heat pump: set **Other port** to `sim://`.

## REST API

The API is reachable on port 8580 of the Home Assistant machine, unless you change or remove
the port under *Network*:

```sh
curl http://homeassistant.local:8580/api/v1/readings/sGlobal.outsideTemp
```

There is no TLS; keep it inside your own network. All requests are described on
<https://thorsten.github.io/foehn/#api>.

## When something does not work

- *no serial port* in the log: choose the adapter under **Serial port**.
- *no MQTT broker found*: install the Mosquitto broker app, or set **MQTT broker**.
- Timeouts: raise **Timeout**, and check that nothing else uses the port.
- Wrong or missing values: most likely the wrong firmware.

Please report what you see, whether it works or not:
<https://github.com/thorsten/foehn/issues>
