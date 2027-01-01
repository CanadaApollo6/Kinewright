#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include "shaders_wgsl.h"
#include "../ui_clips.h"

typedef struct {
    const void *data;
    size_t len;
} Bytes;

static_assert(sizeof(QuadInst) == 80 && sizeof(GlyphInst) == 32);
static_assert(sizeof(ClipRect) == 32 && sizeof(ImageInst) == 64 && UI_ATLAS_DIM == 2048);

enum { MAX_PICTURES = 10 };

typedef struct {
    uint32_t quad_end, glyph_end, slot, instance;
} Band;

typedef struct {
    uint32_t width, height;
    float scale;
    uint32_t atlas_y;
    Bytes quads, glyphs, clips, images, atlas;
    const Band *bands;
    size_t band_count;
} Draw;

extern uint32_t kw_surface_open(void *, void *, uint32_t, const char *, size_t);
extern uint64_t kw_surface_draw(const Draw *);
extern void kw_surface_retire(void);
extern void kw_surface_close(void);

struct UiGpu {
    UiText *text;
    uint32_t width, height, limit;
    float scale;
    bool upload_atlas;
    QuadInst *quads;
    uint32_t capacity;
    GlyphInst glyphs[32768];
    ClipRect clips[UI_CLIP_CAP];
};

UiGpu *ui_gpu_create(const UiSurface *surface, uint32_t width, uint32_t height, float scale) {
    if (!surface) return NULL;
    UiGpu *g = calloc(1, sizeof *g);
    if (!g) return NULL;
    g->text = ui_text_create(scale);
    if (g->text) {
        g->limit = kw_surface_open(surface->display, surface->wl_surface, surface->xcb_window,
                                   ui_shaders_wgsl, sizeof ui_shaders_wgsl - 1);
    }
    if (!g->limit) {
        if (g->text) ui_text_destroy(g->text);
        free(g);
        return NULL;
    }
    g->width = width;
    g->height = height;
    g->scale = scale;
    return g;
}

void ui_gpu_destroy(UiGpu *g) {
    if (!g) return;
    kw_surface_close();
#if UI_LINUX_MEASURE_DIRECT_HB
    ui_measure_forget_text(g->text);
#endif
    ui_text_destroy(g->text);
    free(g->quads);
    free(g);
}

void ui_gpu_resize(UiGpu *g, uint32_t width, uint32_t height, float scale) {
    if (!g) return;
    if (width) g->width = width;
    if (height) g->height = height;
    if (isfinite(scale) && scale >= 0.25f && scale != g->scale) {
        g->scale = scale;
        ui_text_set_scale(g->text, scale);
    }
}

bool ui_gpu_register_face(UiGpu *g, uint32_t face, const uint8_t *spec, uint64_t len, uint32_t weight) {
    if (!g) return false;
    bool ok = ui_text_register_face(g->text, face, spec, len, weight);
#if UI_LINUX_MEASURE_DIRECT_HB
    ui_measure_note_face(g->text, face, spec, len, weight, ok);
#endif
    return ok;
}

uint64_t ui_gpu_render_scene(
    UiGpu *g, const TriInst *tris, uint32_t tn, const QuadInst *quads, uint32_t qn,
    const TextRun *runs, uint32_t rn, const uint8_t *text, uint64_t len,
    const StrokeInst *strokes, uint32_t sn, const ImageInst *images, uint32_t im,
    const ClipRect *clips, uint32_t cn, float sidebar
) {
    if (!g || tn || sn || sidebar > 0 || cn > UI_CLIP_CAP || im > MAX_PICTURES) {
        fprintf(stderr, "Unsupported Blood scene (%u triangles, %u strokes, %u images)\n", tn, sn, im);
        return 0;
    }
    if (qn > g->capacity) {
        QuadInst *larger = realloc(g->quads, qn * sizeof *quads);
        if (!larger) return 0;
        g->quads = larger;
        g->capacity = qn;
    }
    uint32_t mask[UI_BAND_MASK_WORDS], base;
    ui_partition_quads_banded(quads, qn, cn, g->quads, qn, &base, NULL, mask, NULL, NULL, NULL);
    if (base != qn) {
        fprintf(stderr, "Unsupported Blood quad or clip\n");
        return 0;
    }
    for (uint32_t i = 0; i < im; i++) {
        uint32_t slot = images[i].image ^ UI_IMAGE_EXTERNAL;
        if (!slot || slot > MAX_PICTURES || (images[i].flags & UI_FLAG_OVERLAY) ||
            !inst_clip_ok(images[i].flags, cn)) return 0;
        ui_band_mask_set(mask, ui_draw_band(images[i].flags));
    }
    for (uint32_t i = 0; i < rn; i++) {
        if (runs[i].align & UI_RUN_OVERLAY) {
            fprintf(stderr, "Unsupported Blood text overlay\n");
            return 0;
        }
        ui_band_mask_set(mask, ui_run_band(runs + i));
    }
    if (cn) memcpy(g->clips, clips, cn * sizeof *clips);
    Band bands[UI_MAX_DRAW_BAND + 1 + MAX_PICTURES];
    uint32_t glyphs, count, n;
    bool fresh = ui_text_begin_frame(g->text);
    do {
        count = cn;
        glyphs = n = 0;
        uint32_t q = 0;
        for (uint32_t b = ui_band_mask_next(mask, 0); b <= UI_MAX_DRAW_BAND; b = ui_band_mask_next(mask, b + 1)) {
            q = ui_quad_band_end(g->quads, q, qn, b);
            const uint32_t capacity = sizeof g->glyphs / sizeof *g->glyphs;
            uint32_t added = ui_text_shape_band(g->text, runs, rn, text, len, false, g->glyphs, glyphs,
                capacity, g->clips, &count, UI_CLIP_CAP, cn, (int32_t)b);
            if (added > capacity - glyphs || count > UI_CLIP_CAP) return 0;
            Band band = {q, glyphs, 0, 0};
            for (uint32_t i = 0; i < im; i++) {
                if (ui_draw_band(images[i].flags) != b) continue;
                if (band.slot) bands[n++] = band;
                band.slot = images[i].image ^ UI_IMAGE_EXTERNAL;
                band.instance = i;
            }
            glyphs += added;
            band.glyph_end = glyphs;
            bands[n++] = band;
        }
    } while (!fresh && (fresh = ui_text_begin_frame(g->text)));

    uint32_t top = 0, end = 0;
    ui_text_take_dirty(g->text, &top, &end);
    if (g->upload_atlas) {
        top = 0;
        end = UI_ATLAS_DIM;
    }
    Draw draw = {
        g->width, g->height, g->scale, top,
        { g->quads, qn * sizeof *quads },
        { g->glyphs, glyphs * sizeof *g->glyphs },
        { g->clips, count * sizeof *g->clips },
        { images, im * sizeof *images },
        { ui_text_atlas(g->text) + top * UI_ATLAS_DIM, (end - top) * UI_ATLAS_DIM },
        bands, n,
    };
    uint64_t us = kw_surface_draw(&draw);
    g->upload_atlas = !us && end > top;
    return us;
}

UiText *ui_gpu_text(UiGpu *g) { return g ? g->text : NULL; }
uint32_t ui_gpu_max_dim(const UiGpu *g) { return g ? g->limit : UI_MAX_IMAGE_DIM; }
void ui_gpu_retire_swapchain(UiGpu *g) { if (g) kw_surface_retire(); }
void ui_gpu_enable_transparency(UiGpu *) {}
void ui_gpu_set_theme(UiGpu *, bool) {}
void ui_gpu_set_icon_run_prefix(UiGpu *, uint32_t) {}
void ui_gpu_release_image(UiGpu *, uint32_t) {}
uint32_t ui_gpu_upload_image(UiGpu *, uint32_t, const uint8_t *, uint64_t, uint32_t, uint32_t) { return 0; }
bool ui_gpu_post_next(UiGpu *, UiLinuxPostPass, void *) { return false; }
bool ui_gpu_save_png(UiGpu *, const char *) { return false; }
uint64_t ui_gpu_read_pixels(UiGpu *, uint8_t *, uint64_t) { return 0; }
