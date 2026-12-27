# Add particles to a shot

In the **Media** bin, choose **Add particles** at the playhead. Pick a preset. The editor
adds a two-second clip on the top video track if there is room, or creates a track above
the picture. You can do this inside an open shot. Undo removes the clip and any track
created with it in one step.

| Preset | Motion | Starting blend |
| --- | --- | --- |
| Dust | Small warm flecks drift slowly up from a wide line. | Normal |
| Sparks | A point throws a fan of streaks that fall under gravity. | Add |
| Snow | Pale flakes drift down at different speeds. | Normal |
| Confetti | Coloured pieces turn and tumble as they fall. | Normal |
| Embers | Orange points rise and fade. | Add |

## Put the source of the sparks on the picture

Select the Sparks clip and drag its emitter in the viewer. In the Inspector, set **Line width**
to zero for a single point. Widen the line to spread the sources across a horizontal edge.
**Direction** points the centre of the spray. **Spread** opens or narrows the cone.

To make the shower thin out, set a key on **Amount**, move towards the end of the clip
and set a lower value. A value of zero hides every particle. To fade the whole shower,
key the clip's opacity instead. **Emitter X** and **Emitter Y** move the entire field,
including particles already in flight. **Seed** chooses a different arrangement.
Seed keys use **Hold** so the pattern changes only at the key. Changing the lifetime
can also change the pattern abruptly, especially late in a long clip.

**Shutter** controls how far a moving particle stretches along its path during one
frame. Sparks start at 180 degrees, or half a frame. Use zero for no streak. **Colour**
tints the preset, so white keeps the different colours of the confetti.

To move the field with a subject, select the particle clip and open **Plan move…**
in the Inspector. Under **Track** choose **Saved tracks**, pick a path that overlaps
the clip and attach **Transform · Position X / Y**. The track moves the entire
layer. The emitter keeps its own position keys.

## Edit with the agent

Use `add_particle_clip` in the operations list of `prepare_edit_plan`. For example,
on a video track with ID 1 and room for 30 frames at the start, this adds Sparks.

```json
{"op":"add_particle_clip","track":1,"timeline_start":0,"duration":30,"preset":"sparks"}
```

The other presets are `dust`, `snow`, `confetti` and `embers`. Omit `effects` for the
defaults. If you supply a `particles` effect with just a few overrides, the other
controls inherit the preset values. Read the effect ID with `get_timeline_state`,
then use `set_effect_param` or `set_effect_keyframes`. Key times are local to the clip.
Disable the clip to hide the layer.

| Integer parameter | Range | Meaning |
| --- | --- | --- |
| `x_basis_points`, `y_basis_points` | −20,000 to 30,000 | The frame runs from 0 to 10,000 on each axis, starting at top left. |
| `line_basis_points` | 0 to 40,000 | 10,000 spans the frame width. |
| `amount` | 0 to 4,096 | Number of live particles, including any outside the picture. |
| `size_basis_points` | 1 to 2,000 | Nominal diameter. 100 is 1% of the shorter side. |
| `speed_basis_points` | 0 to 40,000 | 10,000 travels one shorter side per second. |
| `gravity_basis_points` | −40,000 to 40,000 | Positive values accelerate downwards, in the same distance units per second squared. |
| `direction_tenths` | −3,600 to 3,600 | Tenths of a degree clockwise from right. Up is −900. |
| `spread_tenths` | 0 to 3,600 | Full angle of the cone in tenths of a degree. |
| `lifetime_ms` | 50 to 30,000 | Milliseconds between births for each particle. |
| `shutter_degrees` | 0 to 360 | Fraction of a frame exposed, in degrees. |
| `seed` | 0 to 2,147,483,647 | Pattern shared by copies of the clip. |
| `red`, `green`, `blue` | 0 to 255 each | sRGB tint. |

## Why a split keeps the picture

The renderer adds the trimmed head to the local frame and uses the frame rate of the
containing timeline. The seed and each particle's number determine its first birth.
Whole lifetimes since then determine which flight to draw, and the remaining fraction
gives the age. Lowering the amount removes the highest numbers first. The particles
that remain keep their ages and trajectories. A seek can draw its destination directly.

The compositor draws a transparent layer in linear light with premultiplied alpha.
Where many particles overlap, it blends up to 512 at a time in 32-bit precision
so even faint flakes contribute. It then applies the clip's effects, opacity,
matte and blend. The same layer can supply a track matte. The clip
has no audio or media file of its own.

This first version works in two dimensions. It has no collisions, depth test against
3D models, custom sprites or direct link from a named motion track to the emitter.
See [the 3D plan](BL1-3D-LAYERS.md) for the next steps.
