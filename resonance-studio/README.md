# Resonance studio

The plugin understands Octo-Fiesta's `starting`, `running`, `completed`, `failed`, `interrupted` and
`cancelled` generation states. Cancellation is a request; use **Check generation** to confirm it.
Saving returns an import ID of 32 hexadecimal characters. **Indexing** means Navidrome has not yet
confirmed the file, and only **Ready** reports that the song is in the library. When the generation
service has no numeric progress, the plugin shows its phase without a percentage.

Resonance studio generates a song on your own Octo-Fiesta server from a style, lyrics, a duration and an
optional seed, then saves it to your library. It is HTTP only: it never uses the Subsonic API and never
sees your account password.

Set the server up on the plugin's page:

- **Octo-Fiesta address** is the server's trusted base address, such as `https://fiesta.example`. The
  plugin adds `/api/nori`; a full generation address pasted in is accepted.
- **Scoped token** is sent as a bearer credential. It is kept in a Secret row and is never written to
  nori's log. The saved job keeps only a fingerprint of the address and token, never the token itself.

The plugin keeps one job at a time. Every step is a tap on the plugin's page; it never polls and makes no
request on its own.

- **Generate** sends `{style, lyrics, duration, seed}` to `POST /api/nori/generation`, which answers
  `202 {id, state}`. It is refused while the saved job is still queued or running. The style is cut to
  3000 characters and the lyrics to 16000. Nori's text rows are one line, so lyrics that need several
  lines may lose their line breaks. The duration is 1 to 900 seconds (default 120), and the seed is a
  whole number (default 42 when the row is empty).
- **Check generation** reads `GET /api/nori/generation/{id}` and shows its state, phase and progress.
- **Cancel generation** posts to `/api/nori/generation/{id}/cancel`.
- **Save to library** posts to `/api/nori/generation/{id}/save`, which answers with an import job. The
  server decides who may save, and saving is always a separate, explicit tap.
- **Check import** reads `GET /api/nori/imports/{id}` and shows how the import stands.

The page says **In your library** only after the import job reports `ready`; before that it shows the
generation and import states as they are. A job made under another address or token is not shown or
operated from the new configuration.

Unknown states, malformed GUIDs and oversized answers are refused, and no response body or token is ever
logged.
