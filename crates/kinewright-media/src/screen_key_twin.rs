//! The CPU reference for a `chroma_key` that takes a lit screen out of the
//! picture. It follows the steps and constants under "The formula" in
//! `docs/MO5-MATTES-AND-KEYS.md`, and names channels where the shader rotates
//! them. The shader follows the same steps, so this catches a shader that
//! departs from them: a swapped channel, a wrong uniform, a lost clamp. It
//! cannot catch a step or a constant that is wrong in the document itself. The
//! made-up shot in `screen_key_fixtures.rs`, whose matte and colours are known
//! without any formula, is what measures that.

use super::LayerParams;
use crate::color_pipeline::decode_bt709;

/// The picture without the screen, and how much of it is there.
pub(crate) fn screen_key(p: &LayerParams, rgb: [f32; 3]) -> ([f32; 3], f32) {
    let screen = [p.key_red, p.key_green, p.key_blue].map(decode_bt709);
    // The channel the screen is lit in. Green wins a tie, then red.
    let main = [1, 0, 2]
        .into_iter()
        .reduce(|best, next| {
            if screen[next] > screen[best] {
                next
            } else {
                best
            }
        })
        .expect("three channels");
    let others = |colour: [f32; 3]| {
        let [a, b] = [colour[(main + 1) % 3], colour[(main + 2) % 3]];
        (a.min(b), a.max(b))
    };
    let between = |(low, high): (f32, f32), at: f32| low + at * (high - low);
    let strength = screen[main] - between(others(screen), 0.5);
    if strength <= 0.02 || rgb.iter().any(|v| !v.is_finite()) {
        return (rgb, 1.0);
    }

    // How much screen light the pixel holds.
    let (low, high) = others(rgb);
    let over = rgb[main] - high;
    let trust = (over / (0.3 * strength)).clamp(0.0, 1.0);
    let light = ((over + trust * 0.5 * (high - low)) / strength).clamp(0.0, 1.0);
    let kept = 1.0 - light;
    let band = ((1.0 - p.key_screen_removal) * p.key_screen_softness).max(0.0001);
    let alpha = ((kept - p.key_screen_removal) / band).clamp(0.0, 1.0);

    if alpha <= 0.0 {
        return ([0.0; 3], 0.0);
    }

    let mut clean = rgb;
    if light > 0.0 {
        let bright = rgb.into_iter().fold(1.0, f32::max);
        clean = std::array::from_fn(|c| {
            let own = (rgb[c] - light * screen[c]) / alpha.max(kept);
            own.max(rgb[c].min(0.0)).min(bright)
        });
    }

    // Screen light that fell on what is left.
    let limit = between(others(clean), p.key_screen_balance);
    if clean[main] > limit {
        let vivid = (clean[main] - between(others(clean), 0.5)) / strength;
        let t = ((vivid - 0.2) / 0.15).clamp(0.0, 1.0);
        let own_colour = t * t * (3.0 - 2.0 * t) * (1.0 - (light * 10.0).min(1.0));
        let reach = screen[main] - between(others(screen), p.key_screen_balance);
        let fell = (clean[main] - limit) / reach.max(0.02);
        let taken = fell * p.key_screen_spill * (1.0 - own_colour);
        clean = std::array::from_fn(|c| (clean[c] - taken * screen[c]).max(clean[c].min(0.0)));
    }
    (clean, alpha)
}
