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
6. A dip from black or white covers the finished clip, its glow and shadow included.
   A dip on an adjustment fades the glow below it without making transparent pixels opaque.
7. Opacity, the other transitions and the blend mode apply to all of it together.

What follows from that:

- A mask on a blurred clip cuts the blurred picture. The part it leaves out is not touched.
- With repeating edges, a cropped blur ends at a sharp crop, and nothing from outside the
  crop bleeds in. With fading edges the crop comes first and its edges are what fades.
- Glow and shadow keep their size and direction when the clip is scaled or turned. They
  may leave the clip's rectangle, and a clip outside the frame still casts into it.
- A track matte shapes the clip and does not cut its glow or shadow. It ends at the frame,
  so outside the frame an inverted one leaves the clip whole and any other leaves nothing.
- The first frame of a dip is the plain colour over the clip's own rectangle, crop, mask and
  matte. A soft mask keeps the same coverage throughout the dip. Shadows fade in
  behind the picture, including where it is partly transparent. With a screen key,
  the dip colour covers only the subject that remains after keying and blur.
  Light around that subject fades without covering the background.
- Several blurs work as one. Several glows or shadows each come from the clip itself and
  not from one another.

A glow's threshold looks at the clip's own colour, so the soft edge of a bright shape
glows like the shape. Light that covers nothing, as in a composite shot with a glow in it,
counts as bright as it is. Where a pixel of such a shot has both, as much of it as its
cover can hold at white counts as a surface and the rest as light. The soft edge of
something brighter than white is therefore taken as white with light on top there, and may
glow less than the same edge outside a shot.

On an **adjustment clip** the three change the picture below it. The adjustment's crop,
mask, matte and opacity then say where the change shows, so a masked blur softens one part
of the frame. A shadow needs transparency below, so it only shows inside a composite shot.

A track matte that reads opacity does not see a glow, because light covers nothing. One
that reads brightness does.

## Light and blend modes

Light from a glow covers nothing. With the `Normal` blend mode it adds to what is below, in
linear light, and hides none of it.

With any other mode a clip and its light go through the mode as one picture. A pixel is
there as far as it has cover or, if that is more, as far as it is bright, at most wholly.
Its colour is what it shows divided by that. So a white glow under `Multiply` or `Darken`
changes nothing, `Add` adds the light, and the result goes smoothly from full cover to none
without a ring at the shape's edge.

Inside a composite shot the same measure says how much lies below a blend mode. `Normal`,
`Screen`, `Lighten` and `Add` over the light of a clip below look in a shot over black as
they do on the timeline, and so does an adjustment that does not grade. `Multiply`,
`Overlay` and `Darken` need something below them: over nothing the clip shows as it is, in
every shot, so beside a light they show more of the clip than on the timeline. They never
take the light away. An adjustment's colour nodes grade light by the colour it has, not by
how faint it is, so a grade that is not a plain gain differs a little there.

A picture holds values up to 65504 times white. A glow that would pass that, by itself or
on top of what is below, is refused with the clip and the frame named, like every other
value a frame cannot hold.

## In review and other tools

- A Studio version review counts the blur, glow and shadow of a title or card as part of
  it, so the rectangle it checks is larger by their reach. The separate reference still of
  that title is left out, and the review says why.
- An adjustment above a title or card that blurs it or lights it changes how it looks, so
  the review marks the title's place as unknown for that time instead of checking it. An
  adjustment with only a shadow does not, because on the main timeline there is a picture
  everywhere below it.
- The overlap check for copied graphics compares the words and ignores what is around them.
- A new picture size lists nothing to check for these effects.
- The matte view of a colour node shows the matte without them.

## Rendering

`picture_passes.rs` draws a layer in stages into half-float pictures just before the layer
itself. A Gaussian with a large radius is made by halving the picture until a short one is
wide enough, so its cost does not grow with the radius. A layer without these effects takes
the path it always took. Each kind of stage is made ready when a layer first needs it.

Every halo is made from the finished shape, which stays as it is, and the result goes back
and forth between two pictures. Sixteen effects on a clip take the same pictures as two.

A clip with light around it, in `Normal`, is added in the shader to a copy of what is below,
so that the sum can be checked. That is one more copy of the frame for each such clip.

A layer that is partly outside the frame gets room for what it casts into the frame. A
clip enlarged beyond the frame is blurred at up to four times the frame's size, as far as
its source has the detail. No picture can be larger than the graphics device allows, which
is 8192 pixels a side in the tests. A frame that wide has no room beside it, so a clip
outside it casts nothing in from the left or right.

A glow around a clip in a composite shot is colour without coverage. Anything that reads a
shot's picture with transparency has to allow for that: a file with straight alpha needs
at least as much alpha as the brightest channel wherever there is light.

## Checks

`picture_twin.rs` works each effect out on the CPU from its definition, with exact Gaussians
in 64-bit floats and none of the renderer's stages. The tests in `picture_fixtures.rs` and
the folder beside it compare the two on software Vulkan, pixel by pixel.

| What is checked | Tolerance |
|---|---|
| Each effect alone, and with crop, mask, transform, opacity and each other | 0.004 of white, or of the pixel's own value where that is brighter |
| The same with a key, a grade, a reframe, sources of other shapes, and every kind of matte | the same |
| A layer with light in every blend mode, on the timeline and in a shot | the same |
| Half way through a dip. Its first frame | the same. 1 half-float step |
| A flat field stays flat under any blur | 2 half-float steps |
| A blur keeps the total light | 0.3% |
| A glow of strength 100 at threshold 0 adds the light it was made from | 0.6% of that light |
| A masked blur outside its mask | exact |
| The same picture at 640 and 320 pixels wide as at 1280 | 0.01 of white |
| A shot and the layers it was made from | 3 half-float steps |
| Preview and the frame handed to the export encoder | 1 of 256 levels |
| A layer without these effects, or with ones that change nothing | exact |

The renderer's Gaussian ends at three and a half deviations, where it is down to a
450th of its middle. Around a lamp many times brighter than white, what it would still
give off further out is missing.

A shadow with less than one pixel of softness is moved by straight interpolation, in the
renderer and the reference alike.

## Cost

Milliseconds added to one 1920x1080 frame by one effect on a title, in a release build on
software Vulkan and on the laptop's integrated GPU (Intel RPL-P). Each number is the
fastest of 11 frames less the fastest plain frames drawn just before and after them, and
the lowest of three runs on the GPU or two on software. A plain frame takes 20 ms on the
GPU and 28 ms on software, reading the picture back included. Other builds were running, so
differences of a few milliseconds mean little on the GPU, and a software number can double
from one run to the next.

| Radius or softness | Blur | Blur, faded edges | Glow | Shadow |
|---|---|---|---|---|
| Software, 50 | 90 | 186 | 141 | 174 |
| Software, 200 | 20 | 23 | 26 | 20 |
| Software, 1000 | 14 | 30 | 27 | 20 |
| Software, 2500 | 19 | 50 | 26 | 24 |
| GPU, 50 | 14 | 10 | 18 | 10 |
| GPU, 200 | 7 | 7 | 7 | 8 |
| GPU, 1000 | 4 | 9 | 8 | 5 |
| GPU, 2500 | 5 | 9 | 8 | 6 |

Of a glow's time, the copy of what is below takes 3 ms on the GPU and 4 ms on software.

The first glowing frame of a session also has to make the filters. On the GPU it takes 42 to
56 ms when the driver has them in its cache and 92 to 116 ms when it has not, and later ones
take 30 ms. On software it takes 123 to 150 ms, and later ones 52 ms.

The dearest radius is a small one, just before the first halving, because all of it is done
at full size. To measure again, with `KINEWRIGHT_PICTURE_BENCH_HARDWARE=1` for the GPU:

```bash
cargo test --release -p kinewright-media --lib cost_of_each_effect -- --ignored --nocapture
```
