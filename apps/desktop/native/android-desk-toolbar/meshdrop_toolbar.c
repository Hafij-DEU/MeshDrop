// SPDX-License-Identifier: Apache-2.0
#include "meshdrop_toolbar.h"
#include "meshdrop_font.h"
#include "desk_layout.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

enum { BACK, HOME, RECENTS, APPS, PORTRAIT, LANDSCAPE, SEPARATE,
       CLOSE, WINDOW_MIN, WINDOW_MAX, WINDOW_CLOSE, DOCK_APP = 100, PICKER_APP = 1000 };
enum { RAIL_WIDTH = 47, NAV_BAR_HEIGHT = 40, APP_STEP = 42, ICON_SIZE = 32 };

static struct app_entry apps[MAX_APPS];
static int app_count;
static char catalog_state[24] = "loading";
static struct stat catalog_stamp;
static Uint64 next_catalog_read;
static bool picker_open;
static int first_row;
static bool custom_frame;
static bool searching;
static bool restore_text_input;
static char query[80];
static char pressed_package[201];
static int dock_offset;
static int last_active = -1;
static int pressed = -1;
static bool captured;
static bool was_hovered;
static SDL_Texture *font;
static bool dark_theme;
static Uint64 requested_icons;

struct colors {
    SDL_Color rail, panel, border, glint, ink, dim, hover, selection, accent;
};

static const struct colors light_colors = {
    {19, 36, 64, 255}, {246, 250, 255, 245}, {189, 208, 242, 255}, {255, 255, 255, 220},
    {19, 30, 52, 255}, {70, 88, 122, 255}, {225, 238, 255, 255}, {207, 225, 253, 255}, {26, 83, 215, 255},
};

static const struct colors dark_colors = {
    {12, 22, 43, 255}, {26, 38, 63, 245}, {59, 81, 126, 255}, {140, 172, 234, 64},
    {238, 244, 255, 255}, {165, 184, 219, 255}, {42, 61, 97, 255}, {49, 72, 118, 255}, {151, 185, 255, 255},
};

#define theme (*theme_colors)
static const struct colors *theme_colors = &light_colors;

static void
apply_theme(const char *value) {
    dark_theme = value && !strcmp(value, "dark");
    theme_colors = dark_theme ? &dark_colors : &light_colors;
}

static int
minimum(int a, int b) {
    return a < b ? a : b;
}

static bool
grouped(void) {
    const char *mode = getenv("MESHDROP_TOOLBAR");
    return mode && !strcmp(mode, "group");
}

/* A mirror of the phone's own screen: only Back, Home and Recents (no app to turn or close). */
static bool
mirrored(void) {
    const char *mode = getenv("MESHDROP_TOOLBAR");
    return mode && !strcmp(mode, "mirror");
}

bool
meshdrop_toolbar_enabled(void) {
    const char *mode = getenv("MESHDROP_TOOLBAR");
    return mode && (!strcmp(mode, "app") || !strcmp(mode, "group") || !strcmp(mode, "mirror"));
}

static bool
fits(int w, int h) {
    return meshdrop_desk_inset(w, h) != 0;
}

int
meshdrop_toolbar_inset(SDL_Window *window) {
    int w, h;
    SDL_GetWindowSize(window, &w, &h);
    return (meshdrop_toolbar_enabled() && !mirrored()) ? meshdrop_desk_inset(w, h) : 0;
}

int
meshdrop_toolbar_top_inset(SDL_Window *window) {
    int w, h;
    SDL_GetWindowSize(window, &w, &h);
    return meshdrop_toolbar_enabled() ? meshdrop_desk_top_inset(w, h) : 0;
}

int
meshdrop_toolbar_bottom_inset(SDL_Window *window) {
    int w, h;
    SDL_GetWindowSize(window, &w, &h);
    return (meshdrop_toolbar_enabled() && fits(w, h)) ? NAV_BAR_HEIGHT : 0;
}

static bool
portrait_now(void) {
    const char *orientation = getenv("MESHDROP_TOOLBAR_ORIENT");
    return orientation && !strcmp(orientation, "portrait");
}

bool
meshdrop_toolbar_tick(void) {
    const char *path = getenv("MESHDROP_TOOLBAR_APPS");
    Uint64 now = SDL_GetTicks64();
    if (!path || now < next_catalog_read) return false;
    next_catalog_read = now + 140;
    struct stat stamp;
    if (stat(path, &stamp) || (stamp.st_ino == catalog_stamp.st_ino
            && stamp.st_mtime == catalog_stamp.st_mtime && stamp.st_size == catalog_stamp.st_size)) return false;

    FILE *file = fopen(path, "r");
    if (!file) return false;
    char line[320];
    if (!fgets(line, sizeof(line), file)) {
        fclose(file);
        return false;
    }
    line[strcspn(line, "\n")] = '\0';
    char *mode = strchr(line, '\t');
    if (mode) *mode++ = '\0';
    apply_theme(mode ? mode : getenv("MESHDROP_TOOLBAR_THEME"));
    snprintf(catalog_state, sizeof(catalog_state), "%.23s", line);
    for (int i = 0; i < app_count; ++i) {
        if (apps[i].icon) SDL_DestroyTexture(apps[i].icon);
        apps[i].icon = NULL;
        apps[i].icon_checked = false;
    }
    app_count = 0;
    while (app_count < MAX_APPS && fgets(line, sizeof(line), file)) {
        struct app_entry *app = &apps[app_count];
        if (sscanf(line, "%d\t%200[A-Za-z0-9_.]\t%80[^\n]", &app->state, app->package, app->label) == 3) {
            ++app_count;
        }
    }
    fclose(file);
    catalog_stamp = stamp;
    if (grouped() && (!app_count || !apps[0].state)) picker_open = true;
    return true;
}

static void
color(SDL_Renderer *renderer, SDL_Color fill) {
    SDL_SetRenderDrawColor(renderer, fill.r, fill.g, fill.b, fill.a);
}

static void
rounded(SDL_Renderer *renderer, SDL_Rect box, int radius, SDL_Color fill) {
    radius = minimum(radius, minimum(box.w, box.h) / 2);
    color(renderer, fill);
    SDL_Rect middle = {box.x, box.y + radius, box.w, box.h - 2 * radius};
    SDL_RenderFillRect(renderer, &middle);
    for (int y = 0; y < radius; ++y) {
        int cut = radius;
        while (cut && (cut - radius) * (cut - radius) + (y - radius) * (y - radius) <= radius * radius) --cut;
        SDL_RenderDrawLine(renderer, box.x + cut, box.y + y, box.x + box.w - cut - 1, box.y + y);
        SDL_RenderDrawLine(renderer, box.x + cut, box.y + box.h - y - 1, box.x + box.w - cut - 1, box.y + box.h - y - 1);
    }
}

static void
panel(SDL_Renderer *renderer, SDL_Rect box, int radius) {
    SDL_Rect shadow = {box.x + 1, box.y + 4, box.w - 2, box.h};
    rounded(renderer, shadow, radius, (SDL_Color) {0, 0, 0, 56});
    rounded(renderer, box, radius, theme.border);
    SDL_Rect surface = {box.x + 1, box.y + 1, box.w - 2, box.h - 2};
    rounded(renderer, surface, radius - 1, theme.panel);
    color(renderer, theme.glint);
    SDL_RenderDrawLine(renderer, box.x + radius, box.y + 1, box.x + box.w - radius - 1, box.y + 1);
}

static unsigned
glyph(unsigned char ch) {
    return (ch >= GLYPH_FIRST && ch < GLYPH_FIRST + GLYPH_COUNT ? ch : '?') - GLYPH_FIRST;
}

static int
text_width(const char *text) {
    int width = 0;
    for (; *text; ++text) width += glyph_widths[glyph(*text)];
    return width;
}

static SDL_Texture *
make_font(SDL_Renderer *renderer) {
    SDL_Texture *texture = SDL_CreateTexture(renderer, SDL_PIXELFORMAT_ARGB8888,
        SDL_TEXTUREACCESS_STREAMING, GLYPH_WIDTH * GLYPH_COUNT, GLYPH_HEIGHT);
    if (!texture) return NULL;
    void *pixels;
    int pitch;
    if (SDL_LockTexture(texture, NULL, &pixels, &pitch)) {
        SDL_DestroyTexture(texture);
        return NULL;
    }
    for (int y = 0; y < GLYPH_HEIGHT; ++y) {
        Uint32 *row = (Uint32 *) ((Uint8 *) pixels + y * pitch);
        for (unsigned i = 0; i < GLYPH_COUNT; ++i) {
            for (int x = 0; x < GLYPH_WIDTH; ++x) {
                Uint32 alpha = ((glyph_rows[i][y] >> (2 * x)) & 3) * 85;
                row[i * GLYPH_WIDTH + x] = alpha << 24 | 0xffffff;
            }
        }
    }
    SDL_UnlockTexture(texture);
    SDL_SetTextureBlendMode(texture, SDL_BLENDMODE_BLEND);
    SDL_SetTextureScaleMode(texture, SDL_ScaleModeLinear);
    return texture;
}

static void
draw_text_scaled(SDL_Renderer *renderer, const char *text, SDL_Rect bounds, SDL_Color fill, bool center, int scale) {
    if (!font || bounds.w < 16 * scale) return;
    char clipped[128];
    snprintf(clipped, sizeof(clipped), "%s", text);
    int length = (int) strlen(clipped);
    if (text_width(clipped) * scale > bounds.w) {
        int budget = bounds.w / scale - text_width("...");
        int used = 0;
        length = 0;
        while (text[length] && used + glyph_widths[glyph(text[length])] <= budget && length < 124) {
            used += glyph_widths[glyph(text[length++])];
        }
        memcpy(clipped + length, "...", 4);
    }
    SDL_SetTextureColorMod(font, fill.r, fill.g, fill.b);
    SDL_Rect dst = {bounds.x, bounds.y + (bounds.h - scale * GLYPH_HEIGHT) / 2, 0, scale * GLYPH_HEIGHT};
    if (center) dst.x += (bounds.w - scale * text_width(clipped)) / 2;
    for (const char *ch = clipped; *ch; ++ch) {
        unsigned i = glyph(*ch);
        dst.w = scale * glyph_widths[i];
        SDL_Rect src = {(int) i * GLYPH_WIDTH, 0, glyph_widths[i], GLYPH_HEIGHT};
        SDL_RenderCopy(renderer, font, &src, &dst);
        dst.x += dst.w;
    }
}

static void
draw_text(SDL_Renderer *renderer, const char *text, SDL_Rect bounds, SDL_Color fill, bool center) {
    draw_text_scaled(renderer, text, bounds, fill, center, 1);
}

static void
icon(SDL_Renderer *renderer, int action, int x, int y, SDL_Color fill) {
    color(renderer, fill);
    switch (action) {
        case BACK: {
            const SDL_Point path[] = {{x + 10, y}, {x + 4, y + 6}, {x + 10, y + 12}};
            SDL_RenderDrawLines(renderer, path, 3);
            break;
        }
        case HOME: {
            const SDL_Point path[] = {{x, y + 6}, {x + 7, y}, {x + 14, y + 6}, {x + 12, y + 6},
                {x + 12, y + 13}, {x + 9, y + 13}, {x + 9, y + 9}, {x + 5, y + 9}, {x + 5, y + 13},
                {x + 2, y + 13}, {x + 2, y + 6}};
            SDL_RenderDrawLines(renderer, path, sizeof(path) / sizeof(path[0]));
            break;
        }
        case RECENTS: {
            SDL_Rect box = {x + 3, y + 2, 10, 11};
            SDL_RenderDrawRect(renderer, &box);
            SDL_RenderDrawLine(renderer, x, y + 5, x, y + 12);
            break;
        }
        case APPS:
            for (int row = 0; row < 2; ++row) {
                for (int col = 0; col < 2; ++col) {
                    SDL_Rect cell = {x + 1 + col * 7, y + row * 7, 5, 5};
                    SDL_RenderDrawRect(renderer, &cell);
                }
            }
            break;
        case PORTRAIT:
        case LANDSCAPE:
        case SEPARATE: {
            SDL_Rect box = action == PORTRAIT ? (SDL_Rect) {x + 3, y, 8, 14} : (SDL_Rect) {x, y + 2, 14, 10};
            SDL_RenderDrawRect(renderer, &box);
            if (action == SEPARATE) {
                SDL_RenderDrawLine(renderer, x + 5, y + 8, x + 10, y + 4);
                SDL_RenderDrawLine(renderer, x + 7, y + 4, x + 10, y + 4);
                SDL_RenderDrawLine(renderer, x + 10, y + 4, x + 10, y + 7);
            }
            break;
        }
        case WINDOW_MIN:
            SDL_RenderDrawLine(renderer, x + 2, y + 9, x + 12, y + 9);
            break;
        case WINDOW_MAX: {
            SDL_Rect box = {x + 2, y + 2, 11, 11};
            SDL_RenderDrawRect(renderer, &box);
            break;
        }
        case WINDOW_CLOSE:
        case CLOSE:
            SDL_RenderDrawLine(renderer, x + 3, y + 3, x + 11, y + 11);
            SDL_RenderDrawLine(renderer, x + 11, y + 3, x + 3, y + 11);
            break;
    }
}

static SDL_Texture *
read_app_icon(SDL_Renderer *renderer, const char *package) {
    const char *catalog = getenv("MESHDROP_TOOLBAR_APPS");
    const char *name = catalog ? strrchr(catalog, '/') : NULL;
    if (!name) return NULL;
    char path[4096];
    int len = snprintf(path, sizeof(path), "%.*s/%s.rgba", (int) (name - catalog), catalog, package);
    if (len < 0 || len >= (int) sizeof(path)) return NULL;
    FILE *file = fopen(path, "rb");
    if (!file) return NULL;
    Uint8 pixels[ICON_SIZE * ICON_SIZE * 4];
    size_t read = fread(pixels, 1, sizeof(pixels), file);
    fclose(file);
    if (read != sizeof(pixels)) return NULL;
    SDL_Texture *img = SDL_CreateTexture(renderer, SDL_PIXELFORMAT_RGBA32,
        SDL_TEXTUREACCESS_STATIC, ICON_SIZE, ICON_SIZE);
    if (!img) return NULL;
    if (SDL_UpdateTexture(img, NULL, pixels, ICON_SIZE * 4) < 0) {
        SDL_DestroyTexture(img);
        return NULL;
    }
    SDL_SetTextureBlendMode(img, SDL_BLENDMODE_BLEND);
    SDL_SetTextureScaleMode(img, SDL_ScaleModeLinear);
    return img;
}

static void
request_picker_icons(const int *indices, int count) {
    if (!count) return;
    Uint64 signature = 14695981039346656037ULL;
    for (int i = 0; i < count; ++i) {
        const unsigned char *pkg = (const unsigned char *) apps[indices[i]].package;
        do {
            signature = (signature ^ *pkg) * 1099511628211ULL;
        } while (*pkg++);
    }
    if (signature == requested_icons) return;
    requested_icons = signature;
    // At most 20 package names per bridge command. Every visible tile gets a request.
    for (int i = 0; i < count; i += 20) {
        fputs("MESHDROP_TOOLBAR icons", stdout);
        for (int j = i; j < count && j < i + 20; ++j) fprintf(stdout, " %s", apps[indices[j]].package);
        fputc('\n', stdout);
    }
    fflush(stdout);
}

static void
draw_app_icon(SDL_Renderer *renderer, SDL_Rect tile, int index) {
    struct app_entry *app = &apps[index];
    if (!app->icon_checked) {
        app->icon_checked = true;
        app->icon = read_app_icon(renderer, app->package);
    }
    if (app->icon) {
        SDL_RenderCopy(renderer, app->icon, NULL, &tile);
    } else {
        static const SDL_Color palette[] = {{60, 84, 138, 255}, {99, 69, 127, 255}, {36, 103, 109, 255}, {118, 73, 70, 255}};
        unsigned tone = 0;
        for (const unsigned char *c = (const unsigned char *) app->package; *c; ++c) tone = tone * 31 + *c;
        rounded(renderer, tile, 7, palette[tone % 4]);
        char initial[] = {app->label[0], '\0'};
        draw_text(renderer, initial, tile, (SDL_Color) {248, 248, 248, 255}, true);
    }
}

static struct layout
layout_for(int w, int h) {
    const struct layout result = meshdrop_desk_layout(w, h, apps, (size_t) app_count,
        grouped() && picker_open, grouped(), custom_frame, searching, query, first_row, dock_offset, last_active);
    first_row = result.first_row;
    dock_offset = result.dock_offset;
    last_active = result.active;
    return result;
}

static SDL_Rect
control(const struct layout *l, int action) {
    if (action == APPS) return (SDL_Rect) {5, l->title.h + 6, RAIL_WIDTH - 10, 36};
    if (action >= BACK && action <= RECENTS) {
        const int left = mirrored() ? 0 : RAIL_WIDTH;
        const int area_w = l->w - left;
        const int btn_w = minimum(64, (area_w - 24) / 3);
        const int gap = minimum(28, (area_w - 3 * btn_w) / 4);
        const int total_w = 3 * btn_w + 2 * gap;
        const int start_x = left + (area_w - total_w) / 2;
        return (SDL_Rect) {start_x + action * (btn_w + gap), l->h - NAV_BAR_HEIGHT + 3, btn_w, NAV_BAR_HEIGHT - 6};
    }
    if (action >= DOCK_APP && action < PICKER_APP) return (SDL_Rect) {5, l->title.h + 51 + APP_STEP * (action - DOCK_APP), RAIL_WIDTH - 10, 38};
    if (action >= WINDOW_MIN && action <= WINDOW_CLOSE) {
        return (SDL_Rect) {l->w - 90 + (action - WINDOW_MIN) * 30, 2, 29, l->title.h - 4};
    }
    const int slot = action == CLOSE ? 1 : action == SEPARATE ? 2 : 0;
    return meshdrop_desk_control(l->tools, grouped(), slot);
}

static SDL_HitTestResult SDLCALL
title_hit_test(SDL_Window *window, const SDL_Point *point, void *unused) {
    (void) unused;
    int w, h;
    SDL_GetWindowSize(window, &w, &h);
    const Uint32 flags = SDL_GetWindowFlags(window);
    if (!fits(w, h) || (flags & SDL_WINDOW_FULLSCREEN)) return SDL_HITTEST_NORMAL;
    if (!(flags & SDL_WINDOW_MAXIMIZED)) {
        const bool left = point->x < 4, right = point->x >= w - 4;
        if (point->y < 4) return left ? SDL_HITTEST_RESIZE_TOPLEFT : right ? SDL_HITTEST_RESIZE_TOPRIGHT : SDL_HITTEST_RESIZE_TOP;
        if (point->y >= h - 4) return left ? SDL_HITTEST_RESIZE_BOTTOMLEFT : right ? SDL_HITTEST_RESIZE_BOTTOMRIGHT : SDL_HITTEST_RESIZE_BOTTOM;
        if (left) return SDL_HITTEST_RESIZE_LEFT;
        if (right) return SDL_HITTEST_RESIZE_RIGHT;
    }
    if (point->y >= meshdrop_desk_top_inset(w, h)) return SDL_HITTEST_NORMAL;
    const struct layout l = layout_for(w, h);
    return point->x < l.tools.x ? SDL_HITTEST_DRAGGABLE : SDL_HITTEST_NORMAL;
}

void
meshdrop_toolbar_setup_window(SDL_Window *window) {
    if (!meshdrop_toolbar_enabled()) return;
    SDL_SetWindowMinimumSize(window, 320, 270);
    custom_frame = SDL_SetWindowHitTest(window, title_hit_test, NULL) == 0;
    if (custom_frame) SDL_SetWindowBordered(window, SDL_FALSE);
}

static bool
inside(SDL_Point p, SDL_Rect r) {
    return SDL_PointInRect(&p, &r);
}

static void
button(SDL_Renderer *r, SDL_Rect cell, SDL_Point pointer, const char *label, int symbol, bool selected, bool rail) {
    if (selected || inside(pointer, cell)) {
        SDL_Color fill = rail ? (SDL_Color) {61, 102, 163, 255} : selected ? theme.selection : theme.hover;
        rounded(r, cell, 9, fill);
    }
    SDL_Color ink = rail ? (SDL_Color) {235, 246, 255, 255} : theme.ink;
    if (label && text_width(label) + 10 <= cell.w) draw_text(r, label, cell, ink, true);
    else if (symbol >= 0) icon(r, symbol, cell.x + (cell.w - 14) / 2, cell.y + (cell.h - 14) / 2, ink);
}

static void
fill(SDL_Renderer *r, SDL_Rect box, SDL_Color tone) {
    color(r, tone);
    SDL_RenderFillRect(r, &box);
}

static SDL_Color
blend_color(SDL_Color a, SDL_Color b, int p) {
    return (SDL_Color) {(a.r * (100 - p) + b.r * p) / 100, (a.g * (100 - p) + b.g * p) / 100,
        (a.b * (100 - p) + b.b * p) / 100, 255};
}

static void
draw_picker(SDL_Renderer *r, const struct layout *l, SDL_Point cursor) {
    const SDL_Color top = dark_theme ? (SDL_Color) {27, 52, 93, 255} : (SDL_Color) {220, 232, 255, 255};
    const SDL_Color bottom = dark_theme ? (SDL_Color) {22, 26, 54, 255} : (SDL_Color) {232, 220, 255, 255};
    for (int y = 0; y < l->h; y += 4) {
        fill(r, (SDL_Rect) {RAIL_WIDTH, y, l->w - RAIL_WIDTH, minimum(4, l->h - y)}, blend_color(top, bottom, 100 * y / l->h));
    }
    panel(r, l->grid, 16);
    const bool show_search = searching || *query;
    if (show_search) {
        rounded(r, l->search, 11, searching ? theme.selection : theme.hover);
        draw_text(r, *query ? query : "Search Android apps", (SDL_Rect) {l->search.x + 11, l->search.y, l->search.w - 22, l->search.h},
            *query ? theme.ink : theme.dim, false);
    }
    if (!l->visible) {
        const char *notice = !strcmp(catalog_state, "loading") ? "Reading Android apps..." :
            !strcmp(catalog_state, "unavailable") ? "App list unavailable" : "No matching apps";
        draw_text(r, notice, l->grid, theme.dim, true);
    }
    const int start = l->first_row * l->columns;
    request_picker_icons(&l->matches[start], l->visible);
    for (int i = 0; i < l->visible; ++i) {
        const int index = l->matches[start + i];
        const SDL_Rect tile = meshdrop_desk_tile(l->grid, l->columns, i, show_search);
        if (inside(cursor, tile)) rounded(r, tile, 10, theme.hover);
        draw_app_icon(r, (SDL_Rect) {tile.x + (tile.w - 45) / 2, tile.y + 10, 45, 45}, index);
        draw_text(r, apps[index].label, (SDL_Rect) {tile.x + 4, tile.y + 57, tile.w - 8, 28}, theme.ink, true);
    }
}

void
meshdrop_toolbar_background(SDL_Renderer *renderer) {
    if (meshdrop_toolbar_enabled()) color(renderer, (SDL_Color) {9, 15, 24, 255});
}

void
meshdrop_toolbar_draw(SDL_Renderer *renderer) {
    if (!meshdrop_toolbar_enabled()) return;
    SDL_Window *window = SDL_RenderGetWindow(renderer);
    int w, h, pixel_w, pixel_h;
    if (!window || SDL_GetRendererOutputSize(renderer, &pixel_w, &pixel_h)) return;
    SDL_GetWindowSize(window, &w, &h);
    if (!fits(w, h)) return;
    if (!font) {
        if (!catalog_stamp.st_ino) apply_theme(getenv("MESHDROP_TOOLBAR_THEME"));
        font = make_font(renderer);
    }
    meshdrop_toolbar_tick();
    const struct layout l = layout_for(w, h);
    SDL_BlendMode blend;
    Uint8 red, green, blue, alpha;
    float sx, sy;
    SDL_RenderGetScale(renderer, &sx, &sy);
    SDL_GetRenderDrawBlendMode(renderer, &blend);
    SDL_GetRenderDrawColor(renderer, &red, &green, &blue, &alpha);
    SDL_RenderSetScale(renderer, (float) pixel_w / w, (float) pixel_h / h);
    SDL_SetRenderDrawBlendMode(renderer, SDL_BLENDMODE_BLEND);

    SDL_Point pointer = {-1, -1};
    if (SDL_GetMouseFocus() == window) SDL_GetMouseState(&pointer.x, &pointer.y);
    if (grouped() && picker_open) draw_picker(renderer, &l, pointer);

    const int left = mirrored() ? 0 : RAIL_WIDTH;
    if (!mirrored()) {
        fill(renderer, (SDL_Rect) {0, 0, RAIL_WIDTH, h}, theme.rail);
        if (grouped()) button(renderer, control(&l, APPS), pointer, NULL, APPS, picker_open, true);
    }
    fill(renderer, (SDL_Rect) {left, h - NAV_BAR_HEIGHT, w - left, NAV_BAR_HEIGHT}, theme.rail);
    fill(renderer, (SDL_Rect) {left, h - NAV_BAR_HEIGHT, w - left, 1}, (SDL_Color) {111, 146, 201, 120});
    for (int i = BACK; i <= RECENTS; ++i) button(renderer, control(&l, i), pointer, NULL, i, false, true);
    for (int i = 0; grouped() && i < l.rail_apps && i + dock_offset < l.grouped_count; ++i) {
        const SDL_Rect cell = control(&l, DOCK_APP + i);
        const int index = i + dock_offset;
        button(renderer, cell, pointer, NULL, -1, apps[index].state == 2, true);
        draw_app_icon(renderer, (SDL_Rect) {cell.x + 5, cell.y + 5, 28, 28}, index);
        if (apps[index].state == 2) fill(renderer, (SDL_Rect) {1, cell.y + 7, 3, 24}, (SDL_Color) {100, 187, 255, 255});
        if (!picker_open && inside(pointer, cell)) {
            const char *label = apps[index].label;
            const int width = minimum(text_width(label) + 18, w - RAIL_WIDTH - 9);
            const SDL_Rect tip = {RAIL_WIDTH + 5, cell.y + 3, width, 29};
            panel(renderer, tip, 8);
            draw_text(renderer, label, tip, theme.ink, true);
        }
    }

    fill(renderer, l.title, theme.panel);
    fill(renderer, (SDL_Rect) {0, l.title.h - 1, w, 1}, theme.border);
    const char *device = getenv("MESHDROP_TOOLBAR_DEVICE");
    char title[128];
    snprintf(title, sizeof(title), "Android Desk%s%s", device && *device ? "  /  " : "", device ? device : "");
    draw_text(renderer, title, (SDL_Rect) {12, 0, l.tools.x - 20, l.title.h}, theme.ink, false);
    const int turn = portrait_now() ? LANDSCAPE : PORTRAIT;
    if (!mirrored()) button(renderer, control(&l, turn), pointer, turn == LANDSCAPE ? "Landscape" : "Portrait", turn, false, false);
    if (!mirrored() && (!grouped() || l.active >= 0)) {
        button(renderer, control(&l, CLOSE), pointer, "Close app", CLOSE, false, false);
        if (grouped()) button(renderer, control(&l, SEPARATE), pointer, "Opt out", SEPARATE, false, false);
    }
    if (custom_frame) {
        for (int i = WINDOW_MIN; i <= WINDOW_CLOSE; ++i) button(renderer, control(&l, i), pointer, NULL, i, false, false);
    }
    SDL_RenderSetScale(renderer, sx, sy);
    SDL_SetRenderDrawBlendMode(renderer, blend);
    SDL_SetRenderDrawColor(renderer, red, green, blue, alpha);
}

static int
hit(const struct layout *l, SDL_Point point) {
    for (int i = BACK; i <= RECENTS; ++i) if (inside(point, control(l, i))) return i;
    if (grouped() && inside(point, control(l, APPS))) return APPS;
    const int turn = portrait_now() ? LANDSCAPE : PORTRAIT;
    if (!mirrored() && inside(point, control(l, turn))) return turn;
    if (!mirrored() && (!grouped() || l->active >= 0) && inside(point, control(l, CLOSE))) return CLOSE;
    if (grouped() && l->active >= 0 && inside(point, control(l, SEPARATE))) return SEPARATE;
    if (custom_frame) {
        for (int i = WINDOW_MIN; i <= WINDOW_CLOSE; ++i) if (inside(point, control(l, i))) return i;
    }
    for (int i = 0; grouped() && i < l->rail_apps && i + dock_offset < l->grouped_count; ++i) {
        const SDL_Rect slot = control(l, DOCK_APP + i);
        if (inside(point, slot)) return DOCK_APP + dock_offset + i;
    }
    if (picker_open) {
        for (int i = 0; i < l->visible; ++i) {
            const SDL_Rect tile = meshdrop_desk_tile(l->grid, l->columns, i, searching || *query);
            if (inside(point, tile)) return PICKER_APP + l->matches[l->first_row * l->columns + i];
        }
    }
    return -1;
}

static void
emit(const char *command, const char *pkg) {
    fprintf(stdout, "MESHDROP_TOOLBAR %s%s%s\n", command, pkg ? " " : "", pkg ? pkg : "");
    fflush(stdout);
}

static void
set_search(bool active) {
    if (active == searching) return;
    searching = active;
    if (active) {
        restore_text_input = SDL_IsTextInputActive();
        SDL_StartTextInput();
    } else if (!restore_text_input) SDL_StopTextInput();
}

static void
set_picker(bool active) {
    picker_open = active;
    if (!active) set_search(false);
}

static const char *
package_at(const struct layout *l, int action) {
    if ((action == CLOSE || action == SEPARATE) && grouped() && l->active >= 0) return apps[l->active].package;
    if (action >= PICKER_APP) return apps[action - PICKER_APP].package;
    if (action >= DOCK_APP) return apps[action - DOCK_APP].package;
    return "";
}

static void
activate(SDL_Window *window, const struct layout *l, int action) {
    static const char *const navigation[] = {"back", "home", "recents"};
    set_search(false);
    if (action == APPS) {
        set_picker(!picker_open || !l->grouped_count);
        if (picker_open && strcmp(catalog_state, "ready")) emit("apps", NULL);
    } else if (action == WINDOW_MIN) {
        SDL_MinimizeWindow(window);
    } else if (action == WINDOW_MAX) {
        if (SDL_GetWindowFlags(window) & SDL_WINDOW_MAXIMIZED) SDL_RestoreWindow(window);
        else SDL_MaximizeWindow(window);
    } else if (action == WINDOW_CLOSE) {
        SDL_Event quit = {.type = SDL_QUIT};
        SDL_PushEvent(&quit);
    } else if (action == CLOSE) {
        emit("close", grouped() ? package_at(l, action) : NULL);
    } else if (action >= DOCK_APP) {
        emit("open", package_at(l, action));
        set_picker(false);
    } else if (action == SEPARATE) {
        emit("standalone", package_at(l, action));
    } else if (action == PORTRAIT || action == LANDSCAPE) {
        emit(action == PORTRAIT ? "portrait" : "landscape", NULL);
    } else if (action >= BACK && action <= RECENTS) {
        if (picker_open && l->grouped_count) set_picker(false);
        emit(navigation[action], NULL);
    }
}

bool
meshdrop_toolbar_event(SDL_Window *window, const SDL_Event *event) {
    if (!meshdrop_toolbar_enabled()) return false;
    int w, h;
    SDL_GetWindowSize(window, &w, &h);
    if (!fits(w, h)) return false;
    const struct layout l = layout_for(w, h);
    SDL_Point point;
    if (event->type == SDL_MOUSEWHEEL) {
        SDL_GetMouseState(&point.x, &point.y);
        if (point.x < RAIL_WIDTH) {
            dock_offset = SDL_clamp(dock_offset - event->wheel.y, 0, SDL_max(0, l.grouped_count - l.rail_apps));
            return true;
        }
        if (picker_open) {
            first_row = SDL_max(0, first_row - event->wheel.y);
            return true;
        }
        return false;
    }
    if (event->type == SDL_KEYDOWN || event->type == SDL_KEYUP) {
        const SDL_Keycode key = event->key.keysym.sym;
        if (picker_open && (event->key.keysym.mod & KMOD_CTRL) && key == SDLK_f) {
            if (event->type == SDL_KEYDOWN) { set_picker(true); set_search(true); }
            return true;
        }
        if (picker_open) {
            if (event->type == SDL_KEYUP && key == SDLK_F5) emit("apps", NULL);
            if (event->type == SDL_KEYDOWN && key == SDLK_BACKSPACE && *query) {
                query[strlen(query) - 1] = '\0';
                first_row = 0;
            }
            if (event->type == SDL_KEYUP && key == SDLK_ESCAPE) {
                if (searching || *query) {
                    query[0] = '\0';
                    set_search(false);
                } else if (l.grouped_count) set_picker(false);
            }
            if (event->type == SDL_KEYUP && key == SDLK_RETURN && searching && l.matched) {
                activate(window, &l, PICKER_APP + l.matches[0]);
            }
            return true;
        }
    }
    if (event->type == SDL_TEXTINPUT && picker_open) {
        if (searching) {
            size_t offset = strlen(query);
            for (const unsigned char *byte = (const unsigned char *) event->text.text; *byte && offset + 1 < sizeof(query); ++byte) {
                if (*byte >= 32 && *byte <= 126) query[offset++] = *byte;
            }
            query[offset] = '\0';
            first_row = 0;
        }
        return true;
    }
    if (event->type == SDL_MOUSEMOTION) {
        point = (SDL_Point) {event->motion.x, event->motion.y};
        bool hovered = hit(&l, point) >= 0;
        bool redraw = hovered || was_hovered;
        was_hovered = hovered;
        return picker_open || captured || (!event->motion.state && redraw);
    }
    if (event->type != SDL_MOUSEBUTTONDOWN && event->type != SDL_MOUSEBUTTONUP) return false;
    point = (SDL_Point) {event->button.x, event->button.y};
    const int left = mirrored() ? 0 : RAIL_WIDTH;
    const bool chrome = point.x < left || point.y < l.title.h || point.y >= h - NAV_BAR_HEIGHT || picker_open;
    if (event->button.button != SDL_BUTTON_LEFT) return chrome;
    const int action = hit(&l, point);
    if (event->type == SDL_MOUSEBUTTONDOWN) {
        captured = chrome;
        pressed = captured ? action : -1;
        snprintf(pressed_package, sizeof(pressed_package), "%s", package_at(&l, pressed));
        return chrome;
    }
    if (!captured) return false;
    captured = false;
    if (pressed == action && !strcmp(pressed_package, package_at(&l, action))) activate(window, &l, action);
    pressed = -1;
    return true;
}
