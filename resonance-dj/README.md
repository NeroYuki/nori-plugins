# Resonance DJ

External and derived IDs (`ext-`, `inst:` and `resonance-inst:`) are excluded without regard to case.

Resonance DJ helps a queue keep going on a Subsonic server (such as Octo-Fiesta):

- **Autofill** adds similar songs after the queue's tail, based on its last local song.
- **Queue ended** starts a new set of similar songs after the last song plays.

Both ask the server's Resonance recommendations through nori's signed Subsonic access. It asks for nori's
own count, up to 15 songs, and the **Most per artist** row (default 2, 1 to 20). Songs already at the end
of the queue, duplicates, provider tracks from outside Subsonic and archive tracks are left out. If the
server has no usable answer, nori's own choice stands.

The **Fill queues** switch on the plugin's page and on the devices sheet (**Playing on**) is on by default.
Turn it off to leave autofill and the end of the queue to nori; off makes no server call at all.

The plugin has no timers, no hooks and no sound processing: it only answers nori's two decider calls.
