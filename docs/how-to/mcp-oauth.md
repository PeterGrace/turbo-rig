# Sign in to an OAuth-protected MCP server

turbo-rig signs in to a remote MCP server (Streamable HTTP) with OAuth 2.1 and PKCE (S256). It
does not run a local web server: you open the consent address in any browser, then paste the
address the browser was sent to back into turbo-rig. This works over SSH and in containers.

Sign-in and tool use with Telekin were exercised once by hand on Linux (see
[release evidence](../reference/release-evidence.md)); other services are not verified. Automated
tests cover only fake issuer and resource services.

## Configure the server

In `mcp.json`:

```json
{ "mcpServers": { "docs": {
  "transport": "http", "url": "https://mcp.example.com/mcp", "auth": "oauth",
  "client_id": "optional-preregistered-public-client",
  "redirect_uri": "http://127.0.0.1:47683/callback",
  "scopes": ["read"]
} } }
```

- `client_id` is optional. Without it turbo-rig registers a public client dynamically, which
  needs an issuer that offers registration; otherwise configure a `client_id`.
- `redirect_uri` is optional and defaults to `http://127.0.0.1:47683/callback`. Nothing
  listens there. A configured value must be HTTPS or a loopback HTTP address, and must be
  allowed for your client at the issuer.
- `scopes` is optional; empty lets the server's metadata decide.

Changing the server URL, client, redirect or scopes starts a separate credential: tokens are
never reused across those changes, or between server names.

## Sign in

1. Open the MCP menu (Alt-C). A server that needs credentials lists `Sign in: <name>`.
2. Press `c` to copy the shown address, then open it in a browser and approve. `c` works while
   nothing is pasted yet (once you paste, letters are typed text).
   - With a local display (Wayland, X11, macOS, Windows) the address goes to the system
     clipboard and the dialog says "Copied to clipboard."
   - Either way turbo-rig also sends it to the terminal clipboard (OSC 52), which works over SSH
     in terminals that allow it. When the system clipboard is not available the dialog says only
     "Sent to the terminal clipboard (OSC 52); if nothing was copied, your terminal may not support
     it", because a terminal never reports whether it copied. Some terminals, and tmux by default,
     ignore OSC 52.
   - If nothing copies, press `v`: the address alone fills the screen with no border, then hold
     Shift and drag to select it (the mouse is captured, so a plain drag does not select).
     Esc or `q` returns to the dialog (Esc there does not cancel the sign-in). A long address
     wraps at the screen edge, and if it needs more rows than the screen has, Up/Down,
     PgUp/PgDn, Home and End scroll it and a line reads "Address: lines X-Y of N", so it is
     never cut silently; select and copy it one screenful at a time. The paste step ignores
     line breaks if you paste it back.
   Only the consent address is ever copied, never the pasted redirect address or any token.
3. The browser is sent to the redirect address and normally shows a connection error. Copy that
   page's full address from the address bar.
4. Paste it into the dialog (the text is hidden) and press Enter. turbo-rig checks it, exchanges
   the code once and connects.

The pasted address must be exactly the redirect you configured plus `code` and `state`
(and `iss` when the issuer sends it). A different state, host, port, path, issuer, a repeated
or extra parameter, a fragment or any whitespace is refused with a fixed message and you can
paste again (a few tries per sign-in). A sign-in expires after ten minutes; Esc cancels it.

## Sign out

MCP menu, `Sign out: <name>`: the server is disconnected and its stored credentials removed.

Sign-out also records a new sign-out marker for that credential in the OS store (it holds no
secret). A refresh pins the marker it started under and does not save once it has changed, and
tokens saved under an older marker are never used. So a refresh running in another turbo-rig
process cannot make a signed-out credential usable again, even if it finishes later.

Sign-out first waits, for a bounded time, for any refresh of that credential in another process
to finish. If that wait runs out, you are still signed out, but turbo-rig reports an error
rather than "Signed out": the other process may still leave an unusable copy of the tokens in
the OS store. Sign out again to remove it. Sign-out does not revoke tokens at the issuer, and an
access token another running process already holds in memory stays valid there until it expires.

If the configuration is reloaded while a sign-in is pending and the server's URL, client,
redirect or scopes changed, the pending sign-in is cancelled and the dialog says so; start the
sign-in again. A paste for the cancelled sign-in is refused, and an exchange already under way
when the settings changed is discarded rather than saved.

## Where credentials live

The OS credential store (the keyring on Linux through the Secret Service, Keychain on macOS,
Credential Manager on Windows). If it is locked or missing, turbo-rig says so and keeps the
sign-in in memory for this run only; it is lost on exit. There is never a plaintext file
fallback. Several turbo-rig processes share one credential and refresh it one at a time under a
lock file in `<global settings dir>/locks/` (owner-only; it holds no secrets).

When a save to the OS store fails after an earlier one succeeded, the newer in-memory copy takes
precedence over the older stored one until the store accepts a write again. A write that timed
out is never allowed to land after a later sign-out: store writes and deletes run one at a time
per credential, and a superseded one is skipped.

### Build and runtime requirements (Linux)

The Secret Service client links libdbus. The build compiles it from the vendored source (the
`vendored` feature of the `keyring` crate), so building needs a C compiler but no `libdbus-1-dev`
or `pkg-config` package. The release binary contains libdbus statically; at runtime it needs only
a session D-Bus and a Secret Service provider (GNOME Keyring, KWallet or similar). Without one,
sign-in stays session-only as described above. The pure-Rust `zbus` backend was rejected because
its dependency tree trips `cargo deny` unmaintained-crate advisories.
