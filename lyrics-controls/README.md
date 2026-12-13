# Lyrics controls

Lyrics controls turns lyrics on or off on your own Octo-Fiesta server from one switch. It uses the
Octo-Fiesta address and the scoped token from your Nori pairing; it never uses the Subsonic API.

- **Octo-Fiesta address** is the server's base address, such as `https://fiesta.example`. The plugin adds
  `/api/nori/lyrics/preferences`; a full endpoint pasted in is left as it is.
- **Scoped token** is sent as a bearer credential. It is kept in a secret row and is never written to
  nori's log.
- **Lyrics** saves the preference the moment you change the switch. If the server refuses or cannot be
  reached, the switch goes back to its previous value.
- **Refresh** reads the server's current value without changing it.

The plugin does not read, fetch or align lyrics, has no timer, and makes no request while you are not
using the switch or **Refresh**. Response bodies and the token are not logged.
