# Custom 3D Vehicle Models (`.glcar`)

Greenlight's Kodo Obsidian 3D vehicle renderer is completely data-driven. Any Mazda (or other supported) vehicle can be added without modifying Rust rendering code or GLSL ES 1.00 shaders by baking a standard Blender glTF 2.0 `.glb` export together with a small `manifest.toml` into a compact binary `.glcar` pack.

The shipped default pack (`assets/vehicles/mazda3-bm-hatch/`) is built through the exact same offline baker (`tools/kodo-car-baker`) documented below.

---

## 1. Blender Coordinate & Scale Conventions

Export your model as **glTF Binary (`.glb`)** with `+Y Up` enabled (Blender's default glTF 2.0 export orientation) and **Apply Modifiers** checked.

| Axis / Convention | Meaning | Notes |
|---|---|---|
| Units | Metric (`1.0` unit = `1.0 m`) | Typical car length is `3.9..5.1 m` (baker rejects extents `> 20 m`) |
| Origin `(0, 0, 0)` | Center of wheelbase on ground plane | `bbox_min.y` should sit near `0.0 m` (bottom of tires) |
| `+Y` | Up (roof) | Standard glTF 2.0 right-handed Y-up |
| `+Z` | Vehicle front (nose / grille) | `-Z` is the rear tailgate / trunk |
| `-X` / `+X` | Symmetric left / right width | `wheel_fl` and `wheel_rl` sit on `-X`, `wheel_fr` and `wheel_rr` sit on `+X` |

Every `.glb` node transform (`matrix` or `translation`/`rotation`/`scale` hierarchy) is baked into canonical world space automatically, including mirrored negative-determinant scales.

---

## 2. Semantic Material Names (`0..=12`)

Assign standard material names in Blender. The baker matches case-insensitively and strips Blender duplicate suffixes such as `.001` automatically (for example, `glass.001` maps to `glass`). Unrecognized material names fall back to `body` with a warning.

| ID | Material Name | Purpose in Kodo Renderer |
|---:|---|---|
| `0` | `body` | Stealth obsidian Z-occluder hull, Fresnel contour, oil thermal glow, diagnostic scan wave |
| `1` | `glass` | Windshield, side DLO, and rear hatch glazing (perimeter boundaries auto-emit `feature_line`) |
| `2` | `trim_dark` | Tires, recessed wheel wells, grille pocket, B-pillar sash, rear matte diffuser, undertray |
| `3` | `metal_accent` | Alloy wheel spokes/rims, chrome Signature Wing, brand emblems, beltline trim, exhaust tips |
| `4` | `lamp_headlight` | DRL blade and Bi-Xenon projector driven by live `u_headlight` |
| `5` | `lamp_taillight` | Rear LED signature blades/rings driven by live `u_taillight` and `u_brake` |
| `6` | `lamp_chmsl` | High-mount center brake lamp strip driven by live `u_brake` |
| `7` | `lamp_fog` | Front fog lamps driven by live `u_fog` |
| `8` | `lamp_tail_housing` | Dark ruby rear taillight housing recess and rear reflectors |
| `9` | `lamp_reverse` | Clear rear reverse-lamp wedge |
| `10` | `lamp_head_lens` | Outer headlamp housing lens contour |
| `11` | `lamp_amber_marker` | Outer corner amber side marker |
| `12` | `feature_line` | Architectural character-line ribbons (hood creases, shoulder waist line, window borders) |

---

## 3. Wheel Node Naming (GPU Wheel Spin)

To enable zero-CPU GPU wheel spin (`u_wheelAngle`), place each wheel mesh in its own Blender object/node named one of the following (case-insensitive, `.001` suffix allowed):

| Node Name (or Alias) | Wheel Tag (`a_wheel`) | Default Side / Axle |
|---|---|---|
| `wheel_fl` (`front_left_wheel`) | `1` | `-X`, front axle (`+Z`) |
| `wheel_fr` (`front_right_wheel`) | `2` | `+X`, front axle (`+Z`) |
| `wheel_rl` (`rear_left_wheel`) | `3` | `-X`, rear axle (`-Z`) |
| `wheel_rr` (`rear_right_wheel`) | `4` | `+X`, rear axle (`-Z`) |

All other nodes receive `a_wheel = 0` (stationary body/chassis). If `wheel_centers` is omitted from `manifest.toml`, the baker computes each wheel's exact bounding-box center automatically from its tagged vertices.

---

## 4. `manifest.toml` Schema

Place `manifest.toml` beside `model.glb` in `assets/vehicles/<model_id>/`:

```toml
# Unique lowercase slug [a-z0-9_-], max 32 bytes.
id = "mazda3-bm-hatch"

# Human-readable label shown in Greenlight Settings, max 64 bytes.
display_name = "Mazda3 Hatchback (2014-2018)"

# Framing scalar (1.0 for compact hatch/sedan; slightly < 1.0 for large SUVs, > 1.0 for roadsters).
scale_fit = 1.0

# Optional: explicit [FL, FR, RL, RR] axle centers in meters.
# Omit to auto-compute from wheel_fl / wheel_fr / wheel_rl / wheel_rr node bounds.
wheel_centers = [
  [-0.7780, 0.3240, 1.3000],
  [ 0.7780, 0.3240, 1.3000],
  [-0.7780, 0.3240, -1.4000],
  [ 0.7780, 0.3240, -1.4000]
]

# Optional: 3D center of engine bay for the Maintenance Oil Change overlay.
# Omit to place automatically in the upper-front hood zone.
engine_bay_anchor = [0.0000, 0.9200, 1.3400]

# Optional: subtle [dx, dy] framing offset for the i-ELOOP side-profile schematic.
ieloop_overlay_fit = [0.0000, 0.0000]

# Automatic architectural feature-line extraction (enabled by default).
extract_creases = true
crease_angle_deg = 42.0
feature_line_width_m = 0.008

# Optional: explicit 3D bloom anchors for exterior lamps.
# Omit any key to auto-compute from the centroid of its matching lamp_* material vertices.
[lamp_bloom_anchors]
front_l = [-0.6336, 0.6300, 2.0280]
front_r = [ 0.6339, 0.6300, 2.0284]
rear_l  = [-0.6293, 0.9220, -2.0423]
rear_r  = [ 0.6294, 0.9220, -2.0424]
fog_l   = [-0.6351, 0.3350, 2.0156]
fog_r   = [ 0.6351, 0.3350, 2.0155]
chmsl   = [ 0.0000, 1.3160, -1.6900]
```

### Automatic `feature_line` Crease Extraction

When `extract_creases = true`, the baker automatically emits thin `+2.0 mm` outward-offset `feature_line` (`mat = 12`) ribbons for:
1. Every `body <-> glass` boundary edge and open `glass` window perimeter edge.
2. Sharp `body` dihedral edges whose face angle is at least `crease_angle_deg` and whose adjacent vertex normals are not smoothly welded (preserving clean curves on smooth body panels and mirrors while outlining Blender sharp edges).

You can also author explicit `feature_line` ribbons directly in Blender (for hood power-bulge lines, Kodo shoulder creases, or diffuser seams).

---

## 5. Vivante GC2000 Performance & Size Budgets

The target i.MX6Q Vivante GC2000 GPU renders all Kodo frames within an `8.0 ms` budget using one static `GL_UNSIGNED_SHORT` VBO/IBO uploaded once off the cold-boot path.

| Constraint | Recommended | Hard Cap (Fail-Closed) |
|---|---|---|
| Vertices | `<= 8,000` | `65,535` (`GL_UNSIGNED_SHORT`) |
| Triangles | `4,000..12,000` | `16,384` (`49,152` indices) |
| Pack size (`.glcar`) | `<= 150 KiB` | `512 KiB` (runtime file loader cap) |

---

## 6. Baking, Inspecting, and Previewing a Pack

`tools/kodo-car-baker` is a standalone, zero-dependency Rust CLI (outside the root workspace):

```bash
# 1. Bake your Blender .glb + manifest.toml into a deterministic .glcar pack
cargo run --manifest-path tools/kodo-car-baker/Cargo.toml -- \
  bake \
  --glb assets/vehicles/my-car/model.glb \
  --manifest assets/vehicles/my-car/manifest.toml \
  --out my-car.glcar

# 2. Verify CRC32, dimensions, vertex/triangle budgets, wheel tags, and all 13 materials
cargo run --manifest-path tools/kodo-car-baker/Cargo.toml -- \
  inspect my-car.glcar

# 3. Render desktop preview PNG frames (requires preview feature)
cargo run --release -p greenlight-kodo --features preview --example kodo_preview -- /tmp/kodo-preview
```

To regenerate the shipped default `mazda3-bm-hatch` source pack and `.glcar` binary deterministically:

```bash
cargo run --manifest-path tools/kodo-car-baker/Cargo.toml -- \
  emit-default-mazda3 \
  --out-dir assets/vehicles/mazda3-bm-hatch \
  --bake-out crates/greenlight-kodo/assets/vehicles/mazda3-bm-hatch.glcar
```

---

## 7. Installing Custom `.glcar` Packs on the Car

Copy any valid `.glcar` file (regular file, `<= 512 KiB`, valid `GLCAR1` CRC32) into persistent storage on the USB drive or head unit:

```text
/mzd-boot/persist/models/<model_id>.glcar
```

At startup, Greenlight validates each `.glcar` pack safely (rejecting symlinks, oversized files, CRC mismatches, or out-of-range indices) and exposes valid packs alongside the bundled default model. If a custom pack is missing or corrupted, Greenlight falls back cleanly to the bundled default or 2D vector art without crashing.
