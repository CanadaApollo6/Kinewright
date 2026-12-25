# Blur, glow and drop shadow

Three effects for any picture clip: footage, stills, titles, solids, composite shots and
adjustment clips. Add them in the Inspector's `MOTION` section or let the agent add them.
Every value can have keys, and copying attributes and saving a move carry them like any
other effect.

## The controls

Every length is a share of the picture's height in basis points, so 100 is 1%. A clip
keeps its look at every preview size and when the project gets another size.

| Effect | Value | Range | New effect |
|---|---|---|---|
| `gaussian_blur` | `radius_basis_points` | 0 to 2500 | 100 |
| | `horizontal_percent`, `vertical_percent` | 0 to 100 | 100 |
| | `edge_token` | 0 repeats the picture's edge, 1 lets it fade out | 0 |
| `glow` | `threshold_percent`, how bright a pixel must look before it glows | 0 to 100 | 50 |
| | `radius_basis_points` | 0 to 2500 | 300 |
| | `strength_percent` | 0 to 400 | 100 |
| | `tint_percent` | 0 to 100 | 0 |
| | `tint_red`, `tint_green`, `tint_blue` | 0 to 255 | 255 |
| `drop_shadow` | `shadow_red`, `shadow_green`, `shadow_blue` | 0 to 255 | 0 |
| | `opacity_percent` | 0 to 100 | 60 |
| | `distance_basis_points` | 0 to 2500 | 100 |
| | `angle_centidegrees`, clockwise from straight up | -36000 to 36000 | 13500 |
| | `softness_basis_points` | 0 to 2500 | 100 |

A radius is two standard deviations of a Gaussian.

## The order

The order does not depend on where an effect is in the clip's list. It is the same in
preview, playback, export, solo and every composite shot.

1. Reframe, colour nodes, looks and the chroma key make the clip's picture.
2. **Blur** softens that picture in the clip's own space, so it grows and turns with the
   clip's transform.
3. Crop, mask, transform and track matte cut it to shape and put it in place.
4. **Glow** adds light around that shape.
5. **Drop shadow** falls under it, from its transparency.
6. Opacity, the transition's wipe and the blend mode apply to all of it together.

What follows from that:

- A mask on a blurred clip cuts the blurred picture. The part it leaves out is not touched.
- With repeating edges, a cropped blur ends at a sharp crop, and nothing from outside the
  crop bleeds in. With fading edges the crop comes first and its edges are what fades.
- Glow and shadow keep their size and direction when the clip is scaled or turned. They
  may leave the clip's rectangle, and a clip outside the frame still casts into it.
- A track matte shapes the clip and does not cut its glow or shadow.
- Light from a glow covers nothing. It adds to what is below, in linear light.
- Several blurs work as one. Several glows or shadows each come from the clip itself and
  not from one another.

On an **adjustment clip** the three change the picture below it. The adjustment's crop,
mask, matte and opacity then say where the change shows, so a masked blur softens one part
of the frame. A shadow needs transparency below, so it only shows inside a composite shot.

A track matte that reads opacity does not see a glow, because light covers nothing. One
that reads brightness does.

## In review and other tools

- A Studio version review counts the blur, glow and shadow of a title or card as part of
  it, so the rectangle it checks is larger by their reach. The separate reference still of
  that title is left out, and the review says why.
- An adjustment that blurs a title does not move it, so the title is still checked.
- The overlap check for copied graphics compares the words and ignores what is around them.
- A new picture size lists nothing to check for these effects.
- The matte view of a colour node shows the matte without them.

## Rendering

`picture_passes.rs` draws a layer in stages into half-float pictures just before the layer
itself. A Gaussian with a large radius is made by halving the picture until a short one is
wide enough, so its cost does not grow with the radius. A layer without these effects takes
the path it always took, and nothing is made for them until the first one is drawn.

A layer that is partly outside the frame gets room for what it casts into the frame. A
clip enlarged beyond the frame is blurred at up to four times the frame's size, as far as
its source has the detail.

A glow around a clip in a composite shot is colour without coverage. Anything that reads a
shot's picture with transparency has to allow for that: a file with straight alpha needs
at least as much alpha as the brightest channel wherever there is light.

## Checks

`picture_twin.rs` works each effect out on the CPU from its definition, with exact Gaussians
in 64-bit floats and none of the renderer's stages. The tests in `picture_fixtures.rs`
compare the two on software Vulkan.

| What is checked | Tolerance |
|---|---|
| Each effect alone, and with crop, mask, transform, opacity and each other | 0.004 of the brightest value, or of white |
| A flat field stays flat under any blur | 2 half-float steps |
| A blur keeps the total light | 0.3% |
| A glow of strength 100 at threshold 0 adds the light it was made from | 0.6% of that light |
| A masked blur outside its mask | exact |
| The same picture at 640 and 320 pixels wide as at 1280 | 0.01 of white |
| A shot and the layers it was made from | 3 half-float steps |
| Preview and the frame handed to the export encoder | 1 of 256 levels |
| A layer without these effects, or with ones that change nothing | exact |

A shadow with less than one pixel of softness is moved by straight interpolation, in the
renderer and the reference alike.

## Cost

Milliseconds added to one 1920x1080 frame by one effect on a title, the median of 11 frames
in a release build. The frame without it takes 35 ms on software Vulkan and 26 ms on the
laptop's integrated GPU (Intel RPL-P), reading the picture back included. Other builds were
running, so differences of a few milliseconds mean little.

| Radius or softness | Blur | Blur, faded edges | Glow | Shadow |
|---|---|---|---|---|
| Software, 50 | 187 | 224 | 201 | 198 |
| Software, 200 | 51 | 61 | 62 | 71 |
| Software, 1000 | 48 | 70 | 47 | 41 |
| Software, 2500 | 41 | 103 | 46 | 41 |
| GPU, 50 | 6 | 11 | 9 | 8 |
| GPU, 200 | 0.3 | 0.9 | 2 | 2 |
| GPU, 1000 | 6 | 8 | 6 | 5 |
| GPU, 2500 | 2 | 7 | 4 | 4 |

The dearest radius is a small one, just before the first halving, because all of it is done
at full size. To measure again, with `KINEWRIGHT_PICTURE_BENCH_HARDWARE=1` for the GPU:

```bash
cargo test --release -p kinewright-media --lib cost_of_each_effect -- --ignored --nocapture
```
