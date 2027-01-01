# Synthetic data setup

Use x86-64 Linux with glibc. Start in the repository root. CPU tests and
Blender exports work without a GPU or a desktop.

Rendering needs a GPU with hardware ray tracing, Vulkan, EGL, OpenGL 4.3
and a DRM device node. Use an NVIDIA driver
[compatible with CUDA 13](https://docs.nvidia.com/deploy/cuda-compatibility/latest/minor-version-compatibility.html)
or an AMD GPU supported by ROCm 7.2 with a ray tracing Vulkan driver
such as Mesa RADV. The AMD path still needs hardware validation.
On shared machines, restrict access to the assigned GPU and its DRM nodes.
Device selection alone does not prevent drivers from probing other cards.

## Tools and libraries

With Nix, enable flakes and run `nix develop .#synth`. The shell provides
uv, Git LFS, Rust and the graphics and Blender libraries. It needs glibc 2.38
or newer. The shell uses the system CA certificates with uv 0.12.5.
Keep them up to date. On NixOS enable `hardware.graphics.enable` and
`programs.nix-ld.enable` for the host driver and uv's Python binaries.

Without Nix, install [uv](https://docs.astral.sh/uv/getting-started/installation/)
0.13.4 or newer (CI uses 0.14.0) and the packages for your distribution.

```sh
# Ubuntu 24.04
sudo apt install git git-lfs libvulkan1 mesa-vulkan-drivers libegl1 libgl1 \
    libegl-mesa0 libgl1-mesa-dri libx11-6 libxrender1 libxfixes3 libxi6 \
    libxkbcommon0 libsm6 libice6 libxext6
# Fedora
sudo dnf install git git-lfs vulkan-loader mesa-vulkan-drivers libglvnd-egl \
    libglvnd-glx mesa-libEGL mesa-dri-drivers libX11 libXrender libXfixes \
    libXi libxkbcommon libSM libICE libXext
```

## Download the inputs

For either setup, fetch just the shipped assets, poses and robot models.
To avoid downloading unrelated LFS files when cloning, prefix your
`git clone` command with `GIT_LFS_SKIP_SMUDGE=1`. Run the following in
the clone. The repository skips the generator assets and poses by default.
Use the same pull command in an existing clone. The empty exclusion
clears that setting for this download only. Repeat it after asset updates
or if an asset checksum fails.

```sh
git lfs install --local
project=tools/machine-learning/synthetic-data
git lfs pull --exclude="" --include="tools/machine-learning/synthetic-data/**,tools/models/robocup/**,tools/models/robots/k1/**,tools/models/robots/t1/**,tools/models/robots/t2/**"
cd "$project"
uv sync --managed-python --locked --project ../../models
```

The first smoke or generation run converts the packed models into
`${XDG_CACHE_HOME:-$HOME/.cache}/robocup-synth`. On a cache miss the
generator runs uv in `tools/models` with Python 3.13. Budget about four
minutes and 460 MiB for the converted models on a four-core machine.
The sync above downloads Blender in advance (about 408 MiB for the wheel, 1.1 GiB installed).
For offline rendering, also run the render sync below while online.
Keep both environments and the uv cache. Each new run builds outfits in
its own cache. This can take several minutes before the first progress line.

## CPU checks

Run these in `synthetic-data`. Include the render group for the CPU Torch
depth and paired capture checks. The Mesa settings enable raster tests
that otherwise skip. Point the first variable at Mesa's EGL vendor JSON
if your distribution installs it elsewhere. Scope these settings to pytest.

```sh
uv sync --managed-python --locked --group render
__EGL_VENDOR_LIBRARY_FILENAMES="${SYNTH_MESA_EGL:-/usr/share/glvnd/egl_vendor.d/50_mesa.json}" \
LIBGL_ALWAYS_SOFTWARE=true GALLIUM_DRIVER=llvmpipe EGL_PLATFORM=surfaceless \
.venv/bin/python -m pytest
../../models/.venv/bin/python -m pytest ../../models/tests
```

The Nix shell sets `SYNTH_MESA_EGL` to its own Mesa manifest.
For a single export or a two-renderer comparison see the
[model tools](../../../models/README.md#robocup-models).

## First image

A CPU sync can remove render packages. After testing, install one render
environment. For NVIDIA (about 5.7 GiB) run

```sh
uv sync --managed-python --locked --no-dev --group render
```

For AMD use the ROCm build of PyTorch instead

```sh
uv sync --managed-python --locked --no-dev --group rocm
```

Run the same smoke test on either GPU

```sh
.venv/bin/python -m robocup_synth smoke --device 0 --output generated/smoke
```

`--device` defaults to 0 and uses PyTorch's numbering after
`CUDA_VISIBLE_DEVICES` or `HIP_VISIBLE_DEVICES`. Nyx matches that GPU by
PCI address. EGL uses the matching DRM node under `/sys/class/drm`.

For generation, `--range START:STOP` selects zero-based pairs and excludes
STOP. Omit the range to render the full plan. Use `--planners` to set the
number of CPU workers per command (default 2). Each command checks for
at least 5 GiB free on the output filesystem at startup.
Captured venues also need space for the largest Gaussian cloud in memory.
Plan for more disk space as the dataset grows.

If driver discovery fails, check the vendor JSON files in `vulkan/icd.d`
and `glvnd/egl_vendor.d` under `/usr/share`, `/etc` or
`/run/opengl-driver/share`. Remove stale overrides such as `VK_DRIVER_FILES`,
`VK_ICD_FILENAMES` or `__EGL_VENDOR_LIBRARY_FILENAMES`.
