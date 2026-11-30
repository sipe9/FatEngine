# Maps

Intermediate map assets (`*.fmap`, canonical JSON per D-008). The cooker turns them into cooked
`*.cmap` files for packaged builds. Editor-standalone builds cook them on the fly.

- `Boot.fmap`: the startup map (M1): clear color and input echo. Entities arrive with the ECS (M8).
- `Instances1k.fmap`, `Instances10k.fmap`, `Instances100k.fmap`, `Instances1M.fmap` (M2.7): the
  performance gate scenes. The same procedural `instance_field` (seed 2027, 3 m spacing) at
  different sizes, with a scripted camera and 64 spinning cubes in SampleGame. Start one with
  `--map Maps/Instances100k`.
- `Meshes.fmap` (M3.4): the imported helmet and suit (`Content/Imported/`) placed side by side as
  scene assets (`settings.scenes`): indexed meshes, bindless material textures and simple
  shading, with an orbiting camera. Start it with `--map Maps/Meshes`.
