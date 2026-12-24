# MOD-873 -- Zero-dependency phone pairing

Requirement (Jeff, Dec 21, 2026): a customer connects the mobile app to
their gateway with **only the Modesty app installed** and **only the
customer's Modesty pairing** -- no second dependency app and no third-party
account. A design requiring a VPN app, a tailnet, or a third-party account
fails on its face.

## Shipped on `main` (gateway side)

- `[tunnel]` config (`crates/modesty-core/src/config.rs`): `provider`
  (`self_hosted_relay` default, `cloudflare_platform`, `direct`), `relay_url`,
  `public_url`. Legacy configs without `[tunnel]` deserialize unchanged.
  `MODESTY_TUNNEL_PROVIDER` / `MODESTY_RELAY_URL` override the file via
  `ModestyConfig::resolved_tunnel()`.
- Swappable provider boundary (`crates/modesty-gateways/src/tunnel.rs`,
  `tunnel_relay.rs`, `tunnel_cloudflare.rs`): `GatewayTunnelProvider` and
  `TunnelManager::from_config(...)` dispatching `SelfHostedRelayTunnel`,
  `CloudflarePlatformTunnel`, and `DirectTunnelProvider`. Cloudflare without
  a provisioned per-customer `public_url` fails closed rather than silently
  falling back to a LAN URL; the self-hosted relay is the documented fallback.

## Direction

Cloudflare Tunnels for Platforms, one tunnel per customer under Onyx's
account (written confirmation pending). The self-hosted relay
(`https://relay.onyxisystems.com`) is the fallback and current default.

## Acceptance (not yet claimed)

Close when demonstrated on a clean phone with only the Modesty app installed
and only the customer's Modesty pairing used. Code and unit tests alone do not
close this issue; a physical clean-phone demo is still required.
