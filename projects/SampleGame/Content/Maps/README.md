# Maps

Intermediate map assets (`*.fmap`, canonical JSON per D-008). The cooker turns them into cooked
`*.cmap` files for packaged builds. Editor-standalone builds cook them on the fly.

- `Boot.fmap`: the startup map (M1): clear color and input echo. Entities arrive with the ECS (M8).
