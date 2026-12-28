# Security policy

## Reporting a vulnerability

Report privately through GitHub private vulnerability reporting: use **Report a vulnerability** on this repository's
**Security** tab. Do not open a public issue or pull request for a vulnerability.

Include the affected version, the steps to reproduce the problem, and what an attacker gains. A problem in Reeve
itself belongs in the [Reeve repository](https://github.com/reeve-iot/reeve/security).

## Supported versions

Security fixes go into the newest release.

## Before you set it up

- **The plugin cannot tell a real Kasa device from another one on the network that poses as it.** Older devices have no login at
  all: whoever reaches one controls it, and its messages can be read and changed on the way. With the login of newer devices,
  the plugin also accepts a device that has no account set, or that still uses one of the factory accounts of TP-Link, which are
  publicly known: whoever reaches such a device controls it. Someone who poses as a device can show a false state and receive its
  commands. Your password is not exposed by that.
- **Devices that ask for a login take the password of your TP-Link account.** The same password opens the account in the cloud.
  Reeve stores the e-mail and the password encrypted, as secret fields. The plugin sends neither of them to anyone; it proves
  to the device that it knows them. It writes neither to the log nor into a message, and it never contacts the internet.
- **Whoever records a login on the network, or asks a device for one, can try out passwords against it**, and read recorded
  messages once one fits.
- The plugin notes failed logins in the storage of Reeve, with 4 bits of a salted hash of the account to notice a change of it: a
  change goes unnoticed in 1 of 16 cases, and then the wait stays as it is.
- The plugin connects only to addresses that a device of a local network can have. It refuses loopback, link-local, shared,
  multicast and reserved addresses, whether they are typed, found or behind a name. A device that is found has to be in a
  network of this machine. With **Listed addresses only**, the plugin contacts no other address.

## What an operator must do

- Keep the devices and Reeve on a network that only trusted people and devices can use.
- Use a long password for the TP-Link account that you use nowhere else.
- After a change of the password, enter the new one in Reeve.
- Install the newest release.
