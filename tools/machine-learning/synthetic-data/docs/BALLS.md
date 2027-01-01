# Optional Sketchfab footballs

These five models carry [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

- [Trionda](https://sketchfab.com/3d-models/fifa-trionda-ball-world-cup-2026-4c577717c59f44a882c48c5d8b5e41f8) by About PES
- [Al Rihla](https://sketchfab.com/3d-models/al-rihla-fifa-world-cup-qatar-2022-26f148946cd04c778f3d413adcd3cff8) by Jesus (Jesus Osco in the file)
- [Brazuka Ball](https://sketchfab.com/3d-models/brazuka-ball-0c4ab6e873fb472ebcc2b1b4eb0f1cbc) by generalista3D (danyelon in the file)
- [Jabulani](https://sketchfab.com/3d-models/jabulani-7ae489b78e114ac290ffbd989729f4a4) by rondinellimorais
- [Teamgeist](https://sketchfab.com/3d-models/adidas-teamgeist-ball-germany-2006-match-ball-570b82c4391c49ddb1e471e6e55de9f4) by Armellino Raffaele

With a free Sketchfab account, select **Download 3D Model** and choose GLB or
the glTF ZIP. After [setup](SETUP.md), import one or more CC BY 4.0 or CC0 1.0 files
from `synthetic-data`. Choose a new output directory.

```sh
.venv/bin/python -m robocup_synth.blender.balls local-balls ~/Downloads/jabulani.glb
```

Copy `recipes/paired.yaml` and add IDs from `local-balls/manifest.tsv` to its
`balls` lists. Pass `--recipe your-copy.yaml --asset-dir local-balls` for generation and release.

The downloads show original brand artwork. The artists’ licences do not cover
the manufacturers’ and organisers’ design and trade mark rights. This project
has no connection to them. Do not commit the folder. Decide for yourself
whether to share a dataset showing these balls. Include `local-balls/CREDITS.md`.
