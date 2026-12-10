# Self-hosting

[Back to README](../README.md) · [中文](SELF_HOSTING.md)

This repository contains the clients only. The signaling and TURN services must be deployed separately; this guide covers the client-side self-hosting configuration. The default server address is `127.0.0.1` port `9099`, which suits a server running on the same machine as the client; enter any other reachable server instead.

When using your own server, update the server before upgrading clients, then configure both ends with the same server address and port.

## 1. Deploy the server

The server is not part of this repository. Follow the documentation of the compatible signaling / TURN server you choose, and record its public address, signaling port, TURN port, and media port range. The signaling service must use a TLS certificate that clients trust.

## 2. Configure desktop clients

For a self-signed deployment, complete the [certificate trust steps](#3-trust-the-tls-certificate) on both clients before checking their connection status.

1. Disconnect existing sessions and open **☰ → Settings**.
2. Scroll down and click **Edit** in the **Self-Hosted Config** row.
3. Enter **Server Address** and **Signal Service Port**, then confirm. The address accepts a hostname or IP (such as `my-server.example.com`), a signaling path (such as `my-server.example.com/signal-path`), or an `https://` / `wss://` URL. An explicit URL port takes precedence; otherwise the separate signaling port is used. Connections always use WSS. Paths must be routed to the signaling WebSocket service by your reverse proxy; an ordinary web page is not a signaling endpoint.
4. Enable the switch beside **Self-Hosted Config**, then click **Save** in the parent settings window.
5. Configure both the controller and host this way. Once both report a server connection, connect using the host's currently displayed ID.

<p align="center">
  <img src="images/desktop-self-hosted-en.png" width="720" alt="Current desktop self-hosting dialog for server address and signaling port" />
</p>

Recheck the device ID after changing servers. Device identities belong to their server; do not assume an old ID carries over.

## 3. Trust the TLS certificate

The signaling certificate must cover the configured hostname/IP and be trusted by the client OS. For a public CA certificate, configure the server's certificate chain as instructed by the server project. For a self-signed deployment, trust the root certificate belonging to your own server.

The default certificate generator includes only `EXTERNAL_IP` in the certificate's subject alternative name. Use that IP in the client, or supply a certificate covering your custom domain. The startup script reuses existing certificates across image upgrades and IP changes in `.env`. If iOS rejects a 3650-day server certificate from the old generator, replace it according to your server documentation and trust the new root on each device.

Default certificates are stored in the data directory's `certs/` folder. Copy your server's `127.0.0.1_root.crt` to the client and run the relevant command. Do not trust a root certificate from an unknown source.

**Windows — administrator PowerShell:**

```powershell
certutil -addstore "Root" "C:\path\to\127.0.0.1_root.crt"
```

**Ubuntu / Debian:**

```bash
sudo cp /path/to/127.0.0.1_root.crt /usr/local/share/ca-certificates/
sudo update-ca-certificates
```

**macOS:**

```bash
sudo security add-trusted-cert -d -r trustRoot \
  -k /Library/Keychains/System.keychain /path/to/127.0.0.1_root.crt
```

Reopen the client afterwards. Self-signed certificates still support encryption; correct root trust and hostname verification are required.

## 4. Web and iOS

- **Web:** the web client is not part of this repository; once deployed, point it at the same signaling service. The browser must trust its certificate; do not disable TLS verification to work around certificate errors.
- **iOS:** enter the signaling host, signaling port, and STUN/TURN port under **Settings → Server**, then apply. After manually installing the root certificate profile, open **Settings → General → About → Certificate Trust Settings** on the device and enable full trust for that root.

## Troubleshooting order

- **Server disconnected / TLS error:** check the host, signaling port, certificate dates, certificate hostname, and root trust.
- **Server connected, device offline:** confirm both clients use the same server, keep the host running, and copy its current ID again.
- **P2P failed:** check the relay setting, Coturn status, relay/media ports, and compatibility between client and server versions.
- **Environment changes ignored:** run `sudo docker compose up -d` from the configuration directory. Restarting existing containers alone does not apply changed environment variables.

See your server documentation for logs, backups, and migration.
