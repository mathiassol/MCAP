# MCAP

Instant Minecraft seed maps and 3D fly-throughs for your **real launcher profiles**, as a fast native Windows app.

Pick any profile from the Minecraft Launcher, Modrinth App, CurseForge, Prism/MultiMC, ATLauncher or GDLauncher. MCAP reads its version, loader, mods, configs and datapacks. You get a seed map you can drag and zoom immediately. Refine it to exact terrain, then press **Play** to fly through the world in 3D.

## Install

PowerShell:

```powershell
irm https://raw.githubusercontent.com/mathiassol/MCAP/main/scripts/install.ps1 | iex
```

cmd / curl:

```bat
curl -fsSL https://raw.githubusercontent.com/mathiassol/MCAP/main/scripts/install.cmd -o %TEMP%\mcap-install.cmd && %TEMP%\mcap-install.cmd
```

Or download **[MCAP-Setup.exe](https://github.com/mathiassol/MCAP/releases/latest/download/MCAP-Setup.exe)**. It is the same small installer every time, and it always pulls the latest release.

MCAP installs per user (no admin rights) to `%LOCALAPPDATA%\Programs\MCAP` and adds Start menu and desktop shortcuts. It checks GitHub releases on startup and updates itself in one click. Uninstall it from *Settings → Apps*.

## Generation tiers

| Tier | What you get | How |
|---|---|---|
| **Biomes** | Biome and elevation map at any zoom, in milliseconds per tile | Native re-implementation of Minecraft's climate sampler and biome lookup |
| **Terrain** | Exact terrain shape, caves, aquifers, ore veins and surface blocks, matching the game block for block | Native re-implementation of the noise router / density functions, surface rules and aquifers, all read from the game's and mods' worldgen data |
| **Exact** | Everything the game generates: structures, trees, features, and blocks and features added by code mods | Runs the real dedicated server (vanilla, Fabric or NeoForge with your mods) headless and reads its region files |

The native generator is data-driven. Datapack-style worldgen mods (Terralith, Tectonic, etc.) and world datapacks work in the Biomes and Terrain tiers. Worldgen changed by mod code needs the Exact tier.

Supported game versions: **1.21.x** (primary target, also 1.19.3–1.20.x) and **26.x**.

## Controls

**Map:** drag to pan, scroll to zoom, double-click to zoom in, `+`/`-` keys, *go to* box (top right).

**Play (3D):** `WASD` move · `Space`/`Shift` up and down · `Ctrl` sprint · scroll changes speed · `Tab` toggles the HUD · `F11` fullscreen · `Esc` returns to the map at your current position.

## How it's built

* **Rust**, one native executable, no runtime dependencies.
* **Renderer:** custom wgpu pipelines (Direct3D 12 / Vulkan).
  * *2D map:* a GPU tile cache. Hillshading, styles, water depth, contours and grids are computed in the shader, so style changes are instant.
  * *3D world:* textured chunk meshes with ambient occlusion and per-chunk camera-relative offsets, so coordinates stay precise anywhere in the world. Rendered with reversed-Z, 4× MSAA, sky and fog. Block textures are streamed into GPU slots on demand.
* **UI:** egui, drawn by the same GPU device, with a monochrome design and Phosphor icons.

| Crate | Purpose |
|---|---|
| `mcap-core` | Shared types: interned blocks and biomes, chunk columns, layered datapacks |
| `mcap-worldgen` | Bit-exact native world generation (`v1_21`, `v26`) |
| `mcap-anvil` | Region file / NBT reader |
| `mcap-exact` | Headless real-server generation, mod filtering, Java discovery |
| `mcap-profiles` | Launcher profile discovery, mod scanning, datapack layering |
| `mcap-assets` | Block models, textures and biome colours from game and mod jars |
| `mcap-render` | wgpu map and world renderers |
| `mcap-update` | GitHub-release self-updater and install logic |
| `apps/mcap` | The desktop app |
| `apps/mcap-setup` | The installer |

Build it with `cargo build --release -p mcap`. See [`scripts/RELEASING.md`](scripts/RELEASING.md) for how releases are cut.

## Notes

* Exact mode downloads and runs the official Minecraft server, which requires accepting the [Minecraft EULA](https://aka.ms/MinecraftEULA). MCAP asks before doing so.
* MCAP never modifies your launcher profiles or worlds; it only reads them.
* Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.
