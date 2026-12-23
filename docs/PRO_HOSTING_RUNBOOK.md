# Modesty Pro Hosting Runbook (MOD-1143)

## Architecture Summary

Each Modesty Pro customer runs as an isolated `modesty serve` process with:
- Dedicated loopback port (`127.0.0.1:<allocated_port>`, default range `18800..=19999`).
- Dedicated customer root (`/srv/modesty/pro/customers/<customer_id>/`, mode `0700`).
- Dedicated `config.toml` (`0600`), `data/gateway_token` (`0600`, 32-byte CSPRNG hex), `data/vault.enc`, `data/master.key`, SQLite databases, and private Hindsight bank (`pro-<customer_id>`, shared firm bank disabled).
- Strict authentication enforced on every API route even on loopback (except local `/api/health` readiness probes and signature-verified webhooks).
- Hosted pairing URI (`modesty://pair?url=...&token=...&name=...&mode=hosted&customer=<customer_id>`) so the mobile app registers a first-class hosted gateway isolated from local gateways.
- Pluggable tunnel adapter (`CloudflarePlatformsTunnelProvisioner` once Cloudflare written confirmation is complete, or `LocalTestTunnelProvisioner` for local/staging proofs).

## Day-2 Operations

Set the hosting root (default `/srv/modesty/pro` or override via `--pro-root`):

```bash
# Provision a new Pro customer gateway
modesty pro --root /srv/modesty/pro provision \
  --customer-id acme-pro \
  --display-name "Acme Studio" \
  --email owner@acme.example

# Start / inspect health / stop / restart
modesty pro --root /srv/modesty/pro start acme-pro
modesty pro --root /srv/modesty/pro health acme-pro
modesty pro --root /srv/modesty/pro restart acme-pro
modesty pro --root /srv/modesty/pro stop acme-pro

# Pause on failed payment (stops gateway, preserves all data and vault)
modesty pro --root /srv/modesty/pro pause acme-pro --reason payment_failed
modesty pro --root /srv/modesty/pro resume acme-pro

# Deprovision on cancellation (exports XChaCha20-Poly1305 archive, removes active data, schedules 30-day purge)
modesty pro --root /srv/modesty/pro deprovision acme-pro

# Daily cron/timer to purge archives past the 30-day retention window
modesty pro --root /srv/modesty/pro purge-expired

# List all provisioned customer gateways
modesty pro --root /srv/modesty/pro list
```

## Systemd Template Deployment

Install `deploy/systemd/modesty-pro@.service` into `/etc/systemd/system/`, reload systemd, and manage instances with `systemctl enable --now modesty-pro@<customer_id>.service`.

## Activating Cloudflare Tunnels for Platforms

Once Jeff sends the drafted written-confirmation email to Cloudflare and receives platform confirmation:
1. Export `MODESTY_CLOUDFLARE_PLATFORMS_CONFIRMED=true`.
2. Export `MODESTY_CLOUDFLARE_ACCOUNT_ID=<account_id>` and seal the platform API token in the host operator vault.
3. Set `MODESTY_PRO_BASE_DOMAIN=modesty.onyxisystems.com` (default).
4. Provisioned customers receive `https://<customer_id>.modesty.onyxisystems.com` mapped to their dedicated `127.0.0.1:<port>` loopback listener.

## Isolation Verification

Run the automated two-customer isolation proof:

```bash
cargo test -p modesty-gateways --offline pro_hosting::tests::two_customers_provisioned_side_by_side_prove_hard_isolation_and_deprovision -- --nocapture
```
