# Audio

| | |
|---|---|
| **Status** | Not started |
| **Milestone** | M10 |
| **Crates** | `fe_audio` |
| **Depends on** | [Platform](platform.md), [Gameplay framework](gameplay-framework.md), [Runtime I/O](runtime-io-and-packaging.md) |
| **Tests** | [TESTING.md → Audio](../TESTING.md#audio) |

## Goals
- 3D positional audio with attenuation, a mixer bus graph, effects (reverb, EQ, compression) and streaming for music and ambience.
- Voice management (virtualization and priority) so that many emitters stay within a fixed voice budget.
- An integration path for middleware (Wwise / FMOD) as an alternative backend.

## Design
- Mixer on a dedicated real-time audio thread, with lock-free command queues from the game thread.
- Platform output: WASAPI (Win64) first. Others in M12.
- Codec: Opus/Vorbis for streamed audio, ADPCM/PCM for short, latency-critical sounds. Encoding happens at cook time.
- Optional later: occlusion and propagation using physics raycasts or the RT scene.

## Work breakdown
1. WASAPI output + mixer + voices
2. Decoding + streaming via `fe_io`
3. 3D spatialization + attenuation + listener
4. Effects + buses + editor sound assets
5. Middleware backend interface
