# Music assistant

Music assistant asks your own Octo-Fiesta server about a song, from that song's menu, or asks a question
you type on the plugin's page. It uses the Octo-Fiesta address and the scoped token from your Nori
pairing; it never uses the Subsonic API and never sees your account password.

- **Octo-Fiesta address** is the server's base address, such as `https://fiesta.example`. The plugin adds
  `/api/nori/assistant/ask`; a full endpoint pasted in is left as it is.
- **Scoped token** is sent as a bearer credential. It is kept in a secret row and is never written to
  nori's log.
- **Search the web** is off by default. Turn it on to let the server search beyond what it knows.
- **Your question** is kept with the plugin's rows, so it is still there next time. It is sent only when
  you tap **Ask**, and is cut to 2000 characters.

**Ask about this song** is a song-menu action with a short preset question. It sends only the question,
the web-search flag, and the song's id, title, artist and album. It never sends filenames, listening
history, lyrics or account tokens, and it is never called automatically when the track changes.

An answer is shown on the song's Details page, with the source links the server returned that are
plain http(s) addresses. Answers are kept only for the open profile and that song, for five minutes, and
a response that arrives after the profile or current song changed is discarded rather than shown or
stored.

The server controls citations: the plugin shows the links it returned, capped at eight, and does not make
up its own. It handles a 503 answer as "unavailable". Response bodies and the token are not logged.
