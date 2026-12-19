// SPDX-License-Identifier: Apache-2.0
#ifndef MESHDROP_TOOLBAR_H
#define MESHDROP_TOOLBAR_H

#include <stdbool.h>
#include <SDL2/SDL.h>


bool meshdrop_toolbar_enabled(void);
bool meshdrop_toolbar_tick(void);
int meshdrop_toolbar_inset(SDL_Window *window);
int meshdrop_toolbar_top_inset(SDL_Window *window);
int meshdrop_toolbar_bottom_inset(SDL_Window *window);
void meshdrop_toolbar_setup_window(SDL_Window *window);
void meshdrop_toolbar_background(SDL_Renderer *renderer);
void meshdrop_toolbar_draw(SDL_Renderer *renderer);
bool meshdrop_toolbar_event(SDL_Window *window, const SDL_Event *event);

#endif
