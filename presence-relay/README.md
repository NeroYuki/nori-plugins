# Presence relay

Presence relay sends what nori is playing to your own Octo-Fiesta server at
`/api/nori/presence`, so another listener or a display can follow along. It is off until you turn it
on.

- **Octo-Fiesta address** is the server's base address, such as `https://fiesta.example`. The plugin adds
  `/api/nori/presence`; if you paste the full endpoint, it is left as it is.
- **Scoped token** is a bearer token made for this device. It is kept in a secret row and is never
  written to nori's log.
- **Device name** is what the server sees as this device. It is required: there is no shared default, so
  two devices do not overwrite each other. Use a different name on each device.

Each playback start, pause and song change is sent with the device, a session id for that playback, a
sequence number, the playback state, the song's title, artist, album and length, the position, and the
current speed. The plugin works the same on a provider profile as on a Subsonic one; it does not use the
Subsonic API.

While playing, the relay can include a bare Subsonic cover or song ID, or a YouTube Music video ID.
It skips cover URLs, paths and image bytes. Linked Octo-Fiesta servers can share the current cover
with Discord through an expiring link or a public YouTube thumbnail. Anyone with the link can view
that image while the link is valid. Discord may cache it.

Values are kept inside what the server accepts: device and session ids are at most 128 characters,
song text at most 300, times at most 24 hours, and speed between 0.25× and 4×. The sequence is
monotonic. A new session id starts when playback starts again after a pause.

Turning **Relay presence** off sends a final `playing:false` clear with the configured address, token and
device name, so the server stops showing this device; it does not just go quiet. Turning it back on
publishes what is playing then. **Send now** sends the current presence once, which is a quick way to
check the address and token. A failed send only writes a status line and, for **Send now**, a short
notice. Response bodies and the token are not logged.

nori's plugin SDK 1.3.3 has no random source for plugins. The session id is therefore the open profile's
id plus a counter kept in the plugin's store; it is unique per playback and per install without using
the token as part of the id. If no profile is open, `local` stands in for the profile id.
