# Proxy player info forwarding

When Vanadite runs behind a proxy, the proxy authenticates players with Mojang and tells the
backend who each player is. Vanadite supports two forwarding protocols:

| `proxy.mode` | Proxy | Channel |
| --- | --- | --- |
| `none` (default) | none; players connect directly | — |
| `vanarelay` | VanaRelay | `vanarelay:player_info` |
| `velocity` | Velocity (modern forwarding) | `velocity:player_info` |

The current VanaRelay development version speaks Velocity modern forwarding, so use
`mode = "velocity"` with it. The `vanarelay` mode adds a per-connection challenge against
replayed logins; it needs a VanaRelay version that implements the `vanarelay:player_info`
channel.

```toml
[proxy]
mode = "velocity"
secret = "at least 32 characters, identical on proxy and backend"
```

The environment variables `VANADITE_PROXY_MODE` (`none`, `vanarelay` or `velocity`) and
`VANADITE_PROXY_SECRET` override `proxy.mode` and `proxy.secret`, so hosting panels can keep
the secret out of the configuration file.

With a proxy mode set, Vanadite does not contact Mojang itself (`server.online_mode` is not
used) and refuses every connection that does not carry a valid signature. The backend port must
therefore not be reachable without the proxy (firewall, private network or `bind` on a private
address).

## Exchange

Forwarding happens during login, after the client's `hello` and before anything else:

1. The backend sends `custom_query` (login plugin request) with transaction id `1` on the
   channel of the configured mode.
2. The proxy answers with `custom_query_answer` for the same transaction id.
3. The backend verifies the answer. On success it uses the forwarded identity; otherwise it
   disconnects the client during login.

A vanilla client that connects directly answers the request without a payload and is
disconnected with "This server only accepts connections through its proxy."

### Request payload

| Mode | Payload |
| --- | --- |
| `vanarelay` | version byte `1`, then a 32-byte random challenge (new for every connection) |
| `velocity` | version byte `1` |

### Answer payload

| Size | Field |
| --- | --- |
| 32 | HMAC-SHA256 signature, keyed with the UTF-8 bytes of the secret |
| … | Player data (below) |

What is signed:

- `vanarelay`: `challenge || player data`. Binding the signature to the challenge means an
  answer recorded on one connection cannot be replayed on another.
- `velocity`: `player data`.

### Player data, version 1

All types as in the Minecraft protocol: VarInt, strings as VarInt byte length plus UTF-8,
UUID as 16 bytes big-endian.

| Type | Field |
| --- | --- |
| VarInt | Forwarding version, `1` |
| String (≤ 64) | Client address as seen by the proxy |
| UUID | Player UUID |
| String (≤ 16) | Player name |
| VarInt (≤ 16) | Number of profile properties |
| per property: String, String, Boolean, optional String | name, value, has signature, signature |

Profile properties include the signed `textures` property, so skins work as in online mode.
Trailing bytes, a different version or an invalid name make the answer invalid.

## Reference implementation

`crates/vanadite-server/src/forwarding.rs` contains the backend side and, in `forwarding::proxy`,
the proxy side used by the tests. The integration test
`vanarelay_forwarding_accepts_the_proxy_and_rejects_others` in
`crates/vanadite-server/tests/join.rs` covers a forwarded login, a direct client and a wrong
secret.

## Changes to the protocol

New versions get a new version number. A backend requests the highest version it supports and a
proxy answers with the highest version both sides support. Changes are recorded in an ADR.

## Tested with VanaRelay

Tested on 2026-12-12 with VanaRelay (development version, offline mode on an isolated test
machine) in front of two Vanadite servers in `velocity` mode, using the test client's `join`
example (`cargo run -p vanadite-testclient --example join -- <proxy address> <name> [commands]`):

- Joining through the proxy works; the backend logs the forwarded name, UUID and address.
- `/server <name>` moves the player to the second backend (configuration restart, new world).
- A direct connection to a backend is refused.
- A backend with a different secret refuses the login, and the proxy reports it.

On 2026-12-13, an online-mode VanaRelay forwarded two Fabric 26.4 logins to a
Vanadite Survival backend on Windows after a mixed-biome chunk encoding fix.
The real-client test did not cover switching between live backends. A stock client
and the original Velocity proxy remain unverified.
