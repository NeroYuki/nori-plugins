# Resonance companion

Resonance companion adds these actions to a song's menu on a Subsonic server (such as Octo-Fiesta):

- **Find similar** asks the server for a mix and shows its handle. Search for that handle to browse the
  mix yourself.
- **Queue similar** adds similar songs after the one playing.
- **Path from now** adds a connected path after the current song, ending at the song you picked.

All of it uses the server's own Resonance endpoints through nori's signed Subsonic access, so the plugin
never sees your password or token.

The **Recommendations** page sets what the plugin asks for:

- **Similar songs** is the count for Find similar and Queue similar (default 20, 1 to 100).
- **Most per artist** is the artist cap (default 2, 1 to 20).
- **Archive tracks** is used only by Find similar (default 0). It is bounded to the similar-songs count
  when the request is made, because nori's rows cannot set one row's maximum from another row's value.
  Queue similar always asks for no archive tracks.
- **Path length** is the most links in a path, counting both ends (default 12, 2 to 20).

The plugin never queues provider tracks from outside Subsonic; ids starting with `ext-`, `inst:` or
`resonance-inst:` are left out without regard to case, as are tracks nori marks as external. A path is
used only when both ends are local, the destination was already in the queue, the returned path is
connected, has no repeats and fits the path length, and the profile, current index, song, queue and
shuffle state have not changed while the server answered. Turning the plugin off leaves the queue as it
is.

nori's plugin SDK 1.3.3 has no queue or library revision token. The plugin reads the queue before and
after the request and compares its ids and external flags, the open profile, the current index and song,
and the shuffle flag. A queue edit that leaves every id in the same order and the same current index and
song cannot be detected through that API; the plugin then treats the queue as unchanged.
