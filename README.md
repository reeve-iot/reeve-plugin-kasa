# Reeve Kasa

A [Reeve](https://github.com/reeve-iot/reeve) plugin for TP-Link Kasa plugs, power strips, wall switches, dimmers, lights
and hubs. It controls them directly over your home network, without the TP-Link cloud.

Documentation and the product overview: [reeve-iot.dev](https://reeve-iot.dev).

The devices stay in the Kasa or Tapo app, and changes made there or at the device show up in Reeve as well. Older devices need
no login. Newer devices, and older ones with newer firmware, are signed in to with the **TP-Link account** they were set up
with. Tapo devices have a plugin of their own, [TP-Link Tapo](https://github.com/reeve-iot/reeve-plugin-tapo).

The plugin opens its connections to the devices itself and accepts only addresses that a device of a local network can have.

## Supported devices

| Devices | In Reeve |
|---|---|
| Plugs, such as HS103, HS110, EP10 and KP125M | outlet; with power, voltage, current and energy when the plug measures |
| Power strips, such as HS300 and EP40M | outlet with one channel for each socket, and the measurements of each |
| Wall switches, such as HS200 and KS205 | switch |
| Dimmers, such as HS220 and KS225 | light with brightness |
| Bulbs and light strips, such as KL110, KL130 and KL430 | light with brightness, colour temperature and colour, as far as the device has them |
| Devices behind a hub KH100, such as the radiator valve KE100 | thermostat, sensor, switch or button, each on its own |

## Requirements

- A Reeve host with Reeve SDK 1.16.0 support, on x86-64 or arm64.
- The devices set up in the Kasa or Tapo app, with current firmware.
- For devices that ask for a login: the e-mail and the password of the TP-Link account, and **Third-Party Compatibility turned on**
  in the Kasa or Tapo app (Me, Third-Party Services).
- The devices reachable from Reeve. When broadcasts do not reach them, as behind a VLAN or in Kubernetes, the plugin needs
  the address of each device.

## Installation

Install **TP-Link Kasa** from the plugin marketplace in Reeve, then add an instance under Integrations. One instance serves all
devices of an account. To add the repository by hand, use the OCI reference `ghcr.io/reeve-iot/reeve-plugin-kasa`.

Read [Before you set it up](SECURITY.md#before-you-set-it-up) first.

## Documentation

- [Operations](docs/operations/README.md): configuration, networks without broadcasts, capabilities, health, upgrades.
- [Architecture](docs/architecture/README.md): how the plugin works.
- [Contributing](CONTRIBUTING.md): building, testing and releasing.

## Licence

MIT, see [LICENSE](LICENSE). The released artifact carries the notices of the third-party packages it contains, see
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). TP-Link, Kasa and Tapo are trademarks of their owner; this project is not
affiliated with TP-Link.
