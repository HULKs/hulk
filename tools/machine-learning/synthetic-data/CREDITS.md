# Asset credits

These credits cover the named assets and their versions in the accompanying manifest. Include the relevant entries with redistributed assets and datasets. Attribution does not imply endorsement.

See [optional footballs](docs/BALLS.md) for Sketchfab downloads and their separate credits.

## Footballs and environments

[CC0 1.0 Universal](https://creativecommons.org/publicdomain/zero/1.0/) applies to the assets below. Credits are voluntary. The [Poly Haven licence](https://polyhaven.com/license) covers the asset files.

| Asset | Work and creator | Preparation |
| --- | --- | --- |
| `dleom_football` | [Soccer Ball](https://dleom.itch.io/3d-soccer-ball) by dLeom | Baked transforms, centred, scaled to unit radius and packed in Blender with panel materials. |
| `polyhaven_football` | [Football](https://polyhaven.com/a/football) by Amal Kumar, Poly Haven | Selected the inflated ball, baked transforms, centred, scaled to unit radius and packed the 2K maps in Blender. |
| `orlando_stadium` | [Orlando Stadium](https://polyhaven.com/a/orlando_stadium) by Dimitrios Savva (photography) and Greg Zaal (processing), Poly Haven | Unmodified 2K HDR environment. |
| `stadium_01` | [Stadium 01](https://polyhaven.com/a/stadium_01) by Sergej Majboroda, Poly Haven | Unmodified 2K HDR environment. |
| `suburban_football_field` | [Suburban Football Field](https://polyhaven.com/a/suburban_football_field) by Grzegorz Wronkowski, Poly Haven | Unmodified 2K HDR environment. |
| `suburban_soccer_park` | [Suburban Soccer Park](https://polyhaven.com/a/suburban_soccer_park) by Dimitrios Savva (photography) and Jarod Guest (processing), Poly Haven | Unmodified 2K HDR environment. |

## People

- [MakeHuman base mesh, targets, default skeleton and weights](https://github.com/makehumancommunity/makehuman/tree/a8bc2d54ff0ac92e78ff71431b1023eda42bf482/makehuman/data) by the MakeHuman team, including Data Collection AB, Joel Palmius and Jonas Hauquier. [CC0 1.0](https://github.com/makehumancommunity/makehuman/blob/a8bc2d54ff0ac92e78ff71431b1023eda42bf482/LICENSE.md#c-the-license-for-the-bundled-assets). HULKs shaped, posed, clothed and simplified the bodies for `person_00` through `person_25`, including crowd variants.
- [MakeHuman system skins](https://static.makehumancommunity.org/assets/assetpacks/makehuman_system_assets.html) by makehuman_system, Data Collection AB, Joel Palmius and Jonas Hauquier. [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/). The 16 diffuse maps used by HULKs have the same RGB pixels as the files in the [system asset pack](https://files.makehumancommunity.org/asset_packs/makehuman_system_assets/makehuman_system_assets_cc0.zip) (original build input [makehuman-data 1.1.1-1.2](https://old-releases.ubuntu.com/ubuntu/pool/universe/m/makehuman/)). HULKs downsampled and tinted the maps, derived a scalp mask and added hair, brows, beards and eyes.
- HULKs created the hair geometry, clothing, accessories, poses and eight shoe styles for these people, released under [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/).

## Robots and scenery

- HULKs measured `observer.npz`, `camera.npz` and `x5.json` and simulated `catalog.npz` and `catalog.json` in `poses/`. These tables contain no images and are covered by the repository licence [GPL-3.0-only](../../../COPYING).
  See the [measured](pose-export/README.md#measured-inputs) and [simulated](pose-export/README.md#rebuild-on-cpu) columns.
- HULKs created the panel geometry, seams, surface maps and prints for `classic`, `orbit`, `bars`, `tiles`, `pulse` and `hoops` under [GPL-3.0-only](../../../COPYING).
- [K1, T1 Standard and T2](https://github.com/BoosterRobotics/booster_assets/tree/12a97516f57469078707afb587a5f84c1cb110d1/robots) by BoosterRobotics. Copyright (c) 2025, BoosterRobotics. [BSD 3-Clause](https://github.com/BoosterRobotics/booster_assets/blob/12a97516f57469078707afb587a5f84c1cb110d1/LICENSE). HULKs adapted the visual meshes and joint definitions into articulated Blender models with added details, materials and controls, exported the models and used the trunks to fit simulated bibs. The full notice, conditions and disclaimer accompany these models in [the Booster notice](../../models/licenses/booster.txt). Include that file with standalone distributions of the models and exports.
- [Inter](https://rsms.me/inter/) by Rasmus Andersson and contributors. Copyright (c) 2016 The Inter Project Authors. [SIL Open Font License 1.1](https://github.com/rsms/inter/blob/master/LICENSE.txt). HULKs typeset the event artwork and other signage with Blender’s bundled typeface. Only the resulting artwork is included.
- [HULKs e.V.](https://github.com/HULKs/hulk) created the venues, goals, equipment, field surfaces, bib tailoring and original print layouts. These works are covered by [GPL-3.0-only](../../../COPYING) except where separately credited above.

## Reviewing the sources

Use the asset ID in [the manifest](assets/manifest.tsv). The editable
masters and [conversion and comparison commands](../../models/README.md#robocup-models)
live in `tools/models`. See [model sources](docs/ARCHITECTURE.md#model-sources)
for the remaining textures and tables. Compare bounds, support points and
cloth clearance before updating a master, its measurements and SHA-256.

People use nodes named `pose.detail.part`. Keep both levels of detail aligned
with `landmarks.npz`, keyed by `person_ID.pose`. Feet use 3×4 affine frames in
left, right order. A missing seat height is NaN. Some poses were individually
refitted. Preserve those fits and update the corresponding hand landmarks
when changing sleeves or wrists.

The manifest credit keys `dleom`, `polyhaven`, `makehuman` and `booster` refer
to the corresponding entries above. `footwear` covers the HULKs shoe designs.
`hulks` covers scenery, goals, equipment, event art, turf and the six generated footballs.
