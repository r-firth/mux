/* clock_gettime and CLOCK_MONOTONIC, for timing holds and animations. */
#define _POSIX_C_SOURCE 200809L

#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <ghostty/vt.h>

#ifndef MUX_VERSION
#define MUX_VERSION "dev"
#endif

typedef void *mux_ghostty_terminal_t;
typedef void *mux_ghostty_renderer_t;
typedef void *mux_ghostty_response_collector_t;
typedef void *mux_ghostty_key_encoder_t;
typedef void *mux_ghostty_mouse_encoder_t;
typedef void *mux_ghostty_selection_gesture_t;

typedef struct {
  GhosttyKeyEncoder encoder;
  GhosttyKeyEvent event;
} mux_ghostty_key_encoder_impl_t;

typedef struct {
  GhosttyMouseEncoder encoder;
  GhosttyMouseEvent event;
} mux_ghostty_mouse_encoder_impl_t;

typedef struct {
  GhosttySelectionGesture gesture;
  GhosttySelectionGestureEvent press;
  GhosttySelectionGestureEvent drag;
  GhosttySelectionGestureEvent release;
  GhosttySelectionGestureEvent autoscroll_tick;
} mux_ghostty_selection_gesture_impl_t;

typedef struct {
  uint8_t has_selection;
  uint8_t dragged;
  uint8_t click_count;
  uint8_t autoscroll;
} mux_ghostty_selection_gesture_status_t;

/* What a program says it is doing, with OSC 7501. Text is cut to fit. */
typedef struct {
  uint8_t state;
  uint8_t kind;
  /* 0 through 100, or -1 when the program gave no percentage. */
  int8_t progress;
  uint8_t app_len;
  uint8_t title_len;
  uint16_t message_len;
  uint8_t app[32];
  uint8_t title[192];
  uint8_t message[512];
} mux_ghostty_program_status_t;

typedef struct {
  uint8_t *bytes;
  size_t len;
  size_t capacity;
  uint16_t cols;
  uint16_t rows;
  uint32_t cell_width_px;
  uint32_t cell_height_px;
  bool failed;
  /* The renderer drawing this terminal, told when a program holds the
   * screen. */
  struct mux_ghostty_renderer_impl *renderer;
  /* The program's last report of what it is doing (OSC 7501), about
   * itself rather than one of its records, until it is taken. */
  mux_ghostty_program_status_t program_status;
  bool has_program_status;
} mux_ghostty_response_collector_impl_t;

typedef struct {
  uint8_t r;
  uint8_t g;
  uint8_t b;
} mux_ghostty_rgb_t;

typedef struct {
  uint32_t text_offset;
  uint32_t text_len;
  uint32_t hyperlink_offset;
  uint32_t hyperlink_len;
  mux_ghostty_rgb_t foreground;
  mux_ghostty_rgb_t background;
  mux_ghostty_rgb_t underline_color;
  uint16_t flags;
  uint8_t underline;
  uint8_t width;
  uint8_t semantic;
  uint8_t selected;
} mux_ghostty_render_cell_t;

typedef struct {
  uint8_t wrapped;
  uint8_t continuation;
  uint8_t dirty;
  /* Whether this frame wrote the row's cells; a kept row's cells are absent. */
  uint8_t rebuilt;
} mux_ghostty_render_row_t;

typedef struct {
  uint16_t cols;
  uint16_t rows;
  uint8_t dirty;
  mux_ghostty_rgb_t background;
  mux_ghostty_rgb_t foreground;
  uint8_t cursor_has_value;
  uint8_t cursor_visible;
  uint8_t cursor_blinking;
  uint8_t cursor_style;
  uint16_t cursor_x;
  uint16_t cursor_y;
  mux_ghostty_rgb_t cursor_color;
  uint64_t scroll_total;
  uint64_t scroll_offset;
  uint64_t scroll_len;
  mux_ghostty_render_row_t *row_metadata;
  mux_ghostty_render_cell_t *cells;
  uint8_t *text;
  size_t text_len;
  /* How soon to draw again though nothing new arrives, in milliseconds:
   * when an animated image's next frame is due, or a program's hold on the
   * screen runs out. Zero when nothing is waiting. */
  uint32_t redraw_in_ms;
  /* Whether this frame is the one a program asked to keep on screen while
   * it draws the next (synchronized output, mode 2026). */
  uint8_t held;
  /* Whether the images placed on screen may have changed since the last
   * frame, so they are worth reading again. */
  uint8_t images_changed;
} mux_ghostty_render_frame_t;

/* One image, or one piece of it, placed on screen. Positions are in cells
 * from the top left of the screen, plus pixels within that cell; sizes are
 * in the pixels of the cell size the terminal was last resized with. */
typedef struct {
  uint64_t image_generation;
  uint32_t image_id;
  int32_t z;
  int32_t col;
  int32_t row;
  uint32_t offset_x;
  uint32_t offset_y;
  uint32_t width;
  uint32_t height;
  uint32_t source_x;
  uint32_t source_y;
  uint32_t source_width;
  uint32_t source_height;
  uint8_t layer;
} mux_ghostty_image_placement_t;

typedef struct mux_ghostty_renderer_impl {
  GhosttyRenderState state;
  GhosttyRenderStateRowIterator rows;
  GhosttyRenderStateRowCells cells;
  mux_ghostty_render_row_t *row_metadata;
  size_t row_capacity;
  mux_ghostty_render_cell_t *cell_storage;
  size_t cell_capacity;
  uint8_t *text;
  size_t text_capacity;
  /* The default colours the last frame's cells were resolved against. */
  bool has_last_colors;
  GhosttyColorRgb last_background;
  GhosttyColorRgb last_foreground;
  /* Whether a frame has been drawn: a terminal nobody draws, as the
   * daemon's, need not capture what it shows when a program holds it. */
  bool drawn;
  /* A program's hold on the screen: while it lasts the render state keeps
   * what was on screen when it began. */
  bool held;
  uint64_t held_since_ms;
  GhosttyRenderStateImageIterator images;
  mux_ghostty_image_placement_t *placements;
  size_t placement_capacity;
  bool has_placements_generation;
  uint64_t placements_generation;
} mux_ghostty_renderer_impl_t;

/* How long a program may keep the screen still before it is drawn anyway,
 * as Ghostty gives up on one that never lets go. */
#define MUX_GHOSTTY_HOLD_LIMIT_MS 1000

/* How much image data a terminal keeps, as Ghostty's own default. */
#define MUX_GHOSTTY_IMAGE_STORAGE_BYTES (320ull * 1024 * 1024)

static uint64_t now_ms(void) {
  struct timespec now;
  clock_gettime(CLOCK_MONOTONIC, &now);
  return (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
}

enum {
  MUX_GHOSTTY_CELL_BOLD = 1u << 0,
  MUX_GHOSTTY_CELL_ITALIC = 1u << 1,
  MUX_GHOSTTY_CELL_FAINT = 1u << 2,
  MUX_GHOSTTY_CELL_BLINK = 1u << 3,
  MUX_GHOSTTY_CELL_INVERSE = 1u << 4,
  MUX_GHOSTTY_CELL_INVISIBLE = 1u << 5,
  MUX_GHOSTTY_CELL_STRIKETHROUGH = 1u << 6,
  MUX_GHOSTTY_CELL_OVERLINE = 1u << 7,
};

static mux_ghostty_rgb_t to_mux_rgb(GhosttyColorRgb color) {
  mux_ghostty_rgb_t result = {color.r, color.g, color.b};
  return result;
}

static GhosttyColorRgb resolve_style_color(
    GhosttyStyleColor color,
    const GhosttyRenderStateColors *colors,
    GhosttyColorRgb fallback) {
  switch (color.tag) {
    case GHOSTTY_STYLE_COLOR_RGB:
      return color.value.rgb;
    case GHOSTTY_STYLE_COLOR_PALETTE:
      return colors->palette[color.value.palette];
    default:
      return fallback;
  }
}

static int ensure_text_capacity(
    uint8_t **text,
    size_t *capacity,
    size_t required) {
  if (required <= *capacity) {
    return 1;
  }
  size_t next = *capacity == 0 ? 256 : *capacity;
  while (next < required) {
    if (next > SIZE_MAX / 2) {
      next = required;
      break;
    }
    next *= 2;
  }
  uint8_t *grown = realloc(*text, next);
  if (grown == NULL) {
    return 0;
  }
  *text = grown;
  *capacity = next;
  return 1;
}

static int ensure_array_capacity(
    void **storage,
    size_t *capacity,
    size_t required,
    size_t element_size) {
  if (required <= *capacity) {
    return 1;
  }
  if (element_size == 0 || required > SIZE_MAX / element_size) {
    return 0;
  }
  size_t next = *capacity == 0 ? 64 : *capacity;
  while (next < required) {
    if (next > SIZE_MAX / 2) {
      next = required;
      break;
    }
    next *= 2;
  }
  if (next > SIZE_MAX / element_size) {
    return 0;
  }
  void *grown = realloc(*storage, next * element_size);
  if (grown == NULL) {
    return 0;
  }
  *storage = grown;
  *capacity = next;
  return 1;
}

static void on_write_pty(
    GhosttyTerminal terminal,
    void *userdata,
    const uint8_t *data,
    size_t len) {
  (void)terminal;
  mux_ghostty_response_collector_impl_t *collector = userdata;
  if (collector == NULL || len == 0 || collector->failed) {
    return;
  }
  if (len > SIZE_MAX - collector->len ||
      !ensure_text_capacity(
          &collector->bytes,
          &collector->capacity,
          collector->len + len)) {
    collector->failed = true;
    return;
  }
  memcpy(collector->bytes + collector->len, data, len);
  collector->len += len;
}

static GhosttyString on_xtversion(
    GhosttyTerminal terminal,
    void *userdata) {
  (void)terminal;
  (void)userdata;
  static const uint8_t version[] = "mux " MUX_VERSION;
  GhosttyString result = {version, sizeof(version) - 1};
  return result;
}

static bool on_color_scheme(
    GhosttyTerminal terminal,
    void *userdata,
    GhosttyColorScheme *out_scheme) {
  (void)terminal;
  (void)userdata;
  *out_scheme = GHOSTTY_COLOR_SCHEME_DARK;
  return true;
}

static bool on_device_attributes(
    GhosttyTerminal terminal,
    void *userdata,
    GhosttyDeviceAttributes *out_attributes) {
  (void)terminal;
  (void)userdata;
  memset(out_attributes, 0, sizeof(*out_attributes));
  out_attributes->primary.conformance_level = GHOSTTY_DA_CONFORMANCE_VT220;
  out_attributes->primary.features[0] = GHOSTTY_DA_FEATURE_SELECTIVE_ERASE;
  out_attributes->primary.features[1] = GHOSTTY_DA_FEATURE_WINDOWING;
  out_attributes->primary.features[2] = GHOSTTY_DA_FEATURE_ANSI_COLOR;
  out_attributes->primary.features[3] = GHOSTTY_DA_FEATURE_CLIPBOARD;
  out_attributes->primary.num_features = 4;
  out_attributes->secondary.device_type = GHOSTTY_DA_DEVICE_TYPE_VT220;
  out_attributes->secondary.firmware_version = 100;
  out_attributes->secondary.rom_cartridge = 0;
  out_attributes->tertiary.unit_id = 0;
  return true;
}

static bool on_size(
    GhosttyTerminal terminal,
    void *userdata,
    GhosttySizeReportSize *out_size) {
  (void)terminal;
  mux_ghostty_response_collector_impl_t *collector = userdata;
  if (collector == NULL) {
    return false;
  }
  out_size->columns = collector->cols;
  out_size->rows = collector->rows;
  out_size->cell_width = collector->cell_width_px;
  out_size->cell_height = collector->cell_height_px;
  return true;
}

int32_t mux_ghostty_response_collector_new(
    uint16_t cols,
    uint16_t rows,
    mux_ghostty_response_collector_t *out_collector) {
  mux_ghostty_response_collector_impl_t *collector = calloc(1, sizeof(*collector));
  if (collector == NULL) {
    return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  }
  collector->cols = cols;
  collector->rows = rows;
  *out_collector = collector;
  return (int32_t)GHOSTTY_SUCCESS;
}

void mux_ghostty_response_collector_free(
    mux_ghostty_response_collector_t raw_collector) {
  mux_ghostty_response_collector_impl_t *collector = raw_collector;
  if (collector == NULL) {
    return;
  }
  free(collector->bytes);
  free(collector);
}

void mux_ghostty_response_collector_set_size(
    mux_ghostty_response_collector_t raw_collector,
    uint16_t cols,
    uint16_t rows,
    uint32_t cell_width_px,
    uint32_t cell_height_px) {
  mux_ghostty_response_collector_impl_t *collector = raw_collector;
  if (collector == NULL) {
    return;
  }
  collector->cols = cols;
  collector->rows = rows;
  collector->cell_width_px = cell_width_px;
  collector->cell_height_px = cell_height_px;
}

int32_t mux_ghostty_response_collector_peek(
    mux_ghostty_response_collector_t raw_collector,
    const uint8_t **out_bytes,
    size_t *out_len) {
  mux_ghostty_response_collector_impl_t *collector = raw_collector;
  if (collector == NULL || out_bytes == NULL || out_len == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  if (collector->failed) {
    collector->failed = false;
    collector->len = 0;
    return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  }
  *out_bytes = collector->bytes;
  *out_len = collector->len;
  return (int32_t)GHOSTTY_SUCCESS;
}

void mux_ghostty_response_collector_clear(
    mux_ghostty_response_collector_t raw_collector) {
  mux_ghostty_response_collector_impl_t *collector = raw_collector;
  if (collector != NULL) {
    collector->len = 0;
  }
}

/* A program begins or ends a hold on the screen while it draws a frame.
 * What is on screen as it begins is captured, so the frame left there is
 * the last one the program finished rather than whatever was drawn last. */
static void on_render_hold(
    GhosttyTerminal terminal,
    void *userdata,
    bool held) {
  mux_ghostty_response_collector_impl_t *collector = userdata;
  if (collector == NULL || collector->renderer == NULL) {
    return;
  }
  mux_ghostty_renderer_impl_t *renderer = collector->renderer;
  if (held && !renderer->drawn) {
    return;
  }
  if (held && !renderer->held) {
    if (ghostty_render_state_update(renderer->state, terminal) !=
        GHOSTTY_SUCCESS) {
      return;
    }
    renderer->held_since_ms = now_ms();
  }
  renderer->held = held;
}

/* Copies at most `capacity` bytes of `text`, ending on a whole UTF-8
 * character. */
static size_t copy_text(uint8_t *out, size_t capacity, GhosttyString text) {
  size_t len = text.len < capacity ? text.len : capacity;
  if (len < text.len) {
    while (len > 0 && (text.ptr[len] & 0xC0) == 0x80) {
      len--;
    }
  }
  if (len > 0) {
    memcpy(out, text.ptr, len);
  }
  return len;
}

/* A program reports what it is doing. Only its report about itself is
 * kept, the root record, as that is what a pane can show. Answering a
 * program asking whether the protocol is known needs this set at all. */
static void on_program_status(
    GhosttyTerminal terminal,
    void *userdata,
    const GhosttyTerminalProgramStatus *report) {
  (void)terminal;
  mux_ghostty_response_collector_impl_t *collector = userdata;
  if (collector == NULL || report == NULL || report->id.len != 0) {
    return;
  }
  mux_ghostty_program_status_t *status = &collector->program_status;
  memset(status, 0, sizeof(*status));
  status->state = (uint8_t)report->state;
  status->kind = (uint8_t)report->kind;
  status->progress = report->progress;
  status->app_len =
      (uint8_t)copy_text(status->app, sizeof(status->app), report->app);
  status->title_len =
      (uint8_t)copy_text(status->title, sizeof(status->title), report->title);
  status->message_len = (uint16_t)copy_text(
      status->message, sizeof(status->message), report->message);
  collector->has_program_status = true;
}

/* The program's last report since this was last asked, if any. */
bool mux_ghostty_response_collector_take_program_status(
    mux_ghostty_response_collector_t raw_collector,
    mux_ghostty_program_status_t *out_status) {
  mux_ghostty_response_collector_impl_t *collector = raw_collector;
  if (collector == NULL || out_status == NULL ||
      !collector->has_program_status) {
    return false;
  }
  *out_status = collector->program_status;
  collector->has_program_status = false;
  return true;
}

/* The pointer shape the program asked for with OSC 22. */
int32_t mux_ghostty_terminal_mouse_shape(
    mux_ghostty_terminal_t terminal,
    uint8_t *out_shape) {
  if (out_shape == NULL) return (int32_t)GHOSTTY_INVALID_VALUE;
  GhosttyMouseShape shape = GHOSTTY_MOUSE_SHAPE_TEXT;
  GhosttyResult result = ghostty_terminal_get(
      (GhosttyTerminal)terminal, GHOSTTY_TERMINAL_DATA_MOUSE_SHAPE, &shape);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  *out_shape = (uint8_t)shape;
  return (int32_t)GHOSTTY_SUCCESS;
}

/* Whether a full-screen program has the terminal on its alternate screen. */
int32_t mux_ghostty_terminal_on_alternate_screen(
    mux_ghostty_terminal_t terminal,
    bool *out_alternate) {
  if (out_alternate == NULL) return (int32_t)GHOSTTY_INVALID_VALUE;
  GhosttyTerminalScreen screen = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
  GhosttyResult result = ghostty_terminal_get(
      (GhosttyTerminal)terminal, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &screen);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  *out_alternate = screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE;
  return (int32_t)GHOSTTY_SUCCESS;
}

/* One bounded step of compressing the terminal's scrollback, for when its
 * pane has gone quiet. `out_pending` says whether another step has work. */
int32_t mux_ghostty_terminal_compress_step(
    mux_ghostty_terminal_t terminal,
    bool *out_pending) {
  if (terminal == NULL || out_pending == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  GhosttyTerminalCompressionResult compression =
      GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE;
  GhosttyResult result = ghostty_terminal_compress(
      (GhosttyTerminal)terminal, GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,
      &compression);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  *out_pending = compression == GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING;
  return (int32_t)GHOSTTY_SUCCESS;
}

/* The bytes of memory the terminal holds: both screens and their images,
 * with compressed history counted at its compressed size. */
int32_t mux_ghostty_terminal_memory_bytes(
    mux_ghostty_terminal_t terminal,
    uint64_t *out_bytes) {
  if (terminal == NULL || out_bytes == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  GhosttyTerminalMemoryUsage usage =
      GHOSTTY_INIT_SIZED(GhosttyTerminalMemoryUsage);
  GhosttyResult result = ghostty_terminal_get(
      (GhosttyTerminal)terminal, GHOSTTY_TERMINAL_DATA_MEMORY_USAGE, &usage);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  *out_bytes = usage.primary_resident_bytes + usage.primary_image_bytes +
               usage.alternate_resident_bytes + usage.alternate_image_bytes;
  return (int32_t)GHOSTTY_SUCCESS;
}

int32_t mux_ghostty_terminal_enable_responses(
    mux_ghostty_terminal_t raw_terminal,
    mux_ghostty_response_collector_t raw_collector,
    mux_ghostty_renderer_t raw_renderer) {
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  mux_ghostty_response_collector_impl_t *collector = raw_collector;
  if (terminal == NULL || collector == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  collector->renderer = raw_renderer;
  GhosttyResult result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_COLS, &collector->cols);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_ROWS, &collector->rows);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_USERDATA, collector);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_WRITE_PTY, (const void *)on_write_pty);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_XTVERSION, (const void *)on_xtversion);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_COLOR_SCHEME, (const void *)on_color_scheme);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal,
      GHOSTTY_TERMINAL_OPT_DEVICE_ATTRIBUTES,
      (const void *)on_device_attributes);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_RENDER_HOLD, (const void *)on_render_hold);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal,
      GHOSTTY_TERMINAL_OPT_PROGRAM_STATUS,
      (const void *)on_program_status);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  return (int32_t)ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_SIZE, (const void *)on_size);
}

/* Decodes a PNG a program sent as a Kitty image: the pixels, as 8-bit RGBA
 * rows with no padding, go in a buffer the decoder asks `alloc` for. */
typedef uint8_t *(*mux_ghostty_png_alloc_fn)(void *context, size_t len);
typedef bool (*mux_ghostty_png_decode_fn)(
    const uint8_t *data,
    size_t len,
    mux_ghostty_png_alloc_fn alloc,
    void *alloc_context,
    uint32_t *out_width,
    uint32_t *out_height,
    uint8_t **out_pixels,
    size_t *out_len);

static mux_ghostty_png_decode_fn png_decoder = NULL;

static uint8_t *png_alloc(void *context, size_t len) {
  return ghostty_alloc((const GhosttyAllocator *)context, len);
}

static bool on_decode_png(
    void *userdata,
    const GhosttyAllocator *allocator,
    const uint8_t *data,
    size_t data_len,
    GhosttySysImage *out) {
  (void)userdata;
  mux_ghostty_png_decode_fn decoder = png_decoder;
  if (decoder == NULL || out == NULL) {
    return false;
  }
  uint32_t width = 0;
  uint32_t height = 0;
  uint8_t *pixels = NULL;
  size_t len = 0;
  if (!decoder(data, data_len, png_alloc, (void *)allocator, &width, &height,
               &pixels, &len)) {
    ghostty_free(allocator, pixels, len);
    return false;
  }
  out->width = width;
  out->height = height;
  out->data = pixels;
  out->data_len = len;
  return true;
}

/* Kitty images sent as PNGs are decoded with `decoder`, for every terminal
 * in the process. */
int32_t mux_ghostty_set_png_decoder(mux_ghostty_png_decode_fn decoder) {
  png_decoder = decoder;
  return (int32_t)ghostty_sys_set(
      GHOSTTY_SYS_OPT_DECODE_PNG,
      decoder == NULL ? NULL : (const void *)on_decode_png);
}

static int32_t configure_terminal(GhosttyTerminal terminal) {
  size_t continuation_limit = 16 * 1024 * 1024;
  GhosttyResult result = ghostty_terminal_set(
      terminal,
      GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES,
      &continuation_limit);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  /* Kitty images come only in the escape sequences themselves. The daemon
   * and each window keep a copy of every pane, and both read what a
   * program sends; a file or shared memory is gone once the first has read
   * it, so programs are told those don't work and send the pixels inline. */
  bool medium = false;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE, &medium);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM, &medium);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE, NULL);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  uint64_t image_limit = MUX_GHOSTTY_IMAGE_STORAGE_BYTES;
  return (int32_t)ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, &image_limit);
}

int32_t mux_ghostty_terminal_new(
    uint16_t cols,
    uint16_t rows,
    mux_ghostty_terminal_t *out_terminal) {
  GhosttyTerminal terminal = NULL;
  GhosttyResult result = ghostty_terminal_new(NULL, &terminal, cols, rows);
  if (result != GHOSTTY_SUCCESS) {
    return (int32_t)result;
  }
  result = (GhosttyResult)configure_terminal(terminal);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_terminal_free(terminal);
    return (int32_t)result;
  }
  *out_terminal = terminal;
  return 0;
}

/* How much history the terminal keeps above its screen, in bytes of
 * Ghostty's own pages; pruning works a page at a time, so the history kept
 * lands within a page of the limit. */
int32_t mux_ghostty_terminal_set_history_limit(
    mux_ghostty_terminal_t terminal,
    size_t max_bytes) {
  return (int32_t)ghostty_terminal_set(
      (GhosttyTerminal)terminal,
      GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
      &max_bytes);
}

int32_t mux_ghostty_terminal_apply_theme(
    mux_ghostty_terminal_t raw_terminal,
    const mux_ghostty_rgb_t *background,
    const mux_ghostty_rgb_t *foreground,
    const mux_ghostty_rgb_t *cursor,
    const uint8_t *palette_indices,
    const mux_ghostty_rgb_t *palette_colors,
    size_t palette_len) {
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (terminal == NULL ||
      (palette_len > 0 &&
       (palette_indices == NULL || palette_colors == NULL))) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  GhosttyResult result;
  if (background != NULL) {
    GhosttyColorRgb color = {background->r, background->g, background->b};
    result = ghostty_terminal_set(
        terminal, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &color);
    if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  }
  if (foreground != NULL) {
    GhosttyColorRgb color = {foreground->r, foreground->g, foreground->b};
    result = ghostty_terminal_set(
        terminal, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &color);
    if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  }
  if (cursor != NULL) {
    GhosttyColorRgb color = {cursor->r, cursor->g, cursor->b};
    result = ghostty_terminal_set(
        terminal, GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, &color);
    if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  }
  if (palette_len > 0) {
    GhosttyColorRgb palette[256];
    result = ghostty_terminal_get(
        terminal, GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, palette);
    if (result != GHOSTTY_SUCCESS) return (int32_t)result;
    for (size_t i = 0; i < palette_len; i++) {
      const uint8_t index = palette_indices[i];
      palette[index] = (GhosttyColorRgb){
          palette_colors[i].r,
          palette_colors[i].g,
          palette_colors[i].b,
      };
    }
    result = ghostty_terminal_set(
        terminal, GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, palette);
    if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  }
  return (int32_t)GHOSTTY_SUCCESS;
}

int32_t mux_ghostty_terminal_restore(
    const uint8_t *snapshot,
    size_t snapshot_len,
    mux_ghostty_terminal_t *out_terminal) {
  GhosttySnapshotDecoder decoder = NULL;
  GhosttyResult result = ghostty_snapshot_decoder_new_buf(
      NULL, &decoder, snapshot, snapshot_len);
  if (result != GHOSTTY_SUCCESS) {
    return (int32_t)result;
  }

  /* History comes back compressed, a page at a time, so restoring a pane
   * with a long history never holds all of it uncompressed. */
  bool compress_history = true;
  result = ghostty_snapshot_decoder_set(
      decoder, GHOSTTY_SNAPSHOT_DECODER_OPT_COMPRESS_HISTORY,
      &compress_history);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_snapshot_decoder_free(decoder);
    return (int32_t)result;
  }

  GhosttyTerminal terminal = NULL;
  result = ghostty_snapshot_decoder_decode(decoder, &terminal);
  ghostty_snapshot_decoder_free(decoder);
  if (result != GHOSTTY_SUCCESS) {
    return (int32_t)result;
  }

  result = (GhosttyResult)configure_terminal(terminal);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_terminal_free(terminal);
    return (int32_t)result;
  }
  *out_terminal = terminal;
  return 0;
}

void mux_ghostty_terminal_free(mux_ghostty_terminal_t terminal) {
  ghostty_terminal_free((GhosttyTerminal)terminal);
}

void mux_ghostty_terminal_write(
    mux_ghostty_terminal_t terminal,
    const uint8_t *bytes,
    size_t len) {
  ghostty_terminal_vt_write((GhosttyTerminal)terminal, bytes, len);
}

int32_t mux_ghostty_terminal_kitty_keyboard_flags(
    mux_ghostty_terminal_t terminal,
    uint8_t *out_flags) {
  if (out_flags == NULL) return (int32_t)GHOSTTY_INVALID_VALUE;
  return (int32_t)ghostty_terminal_get(
      (GhosttyTerminal)terminal,
      GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
      out_flags);
}

int32_t mux_ghostty_terminal_resize(
    mux_ghostty_terminal_t terminal,
    uint16_t cols,
    uint16_t rows,
    uint32_t cell_width_px,
    uint32_t cell_height_px) {
  return (int32_t)ghostty_terminal_resize(
      (GhosttyTerminal)terminal,
      cols,
      rows,
      cell_width_px,
      cell_height_px);
}

int32_t mux_ghostty_terminal_set_selection(
    mux_ghostty_terminal_t raw_terminal,
    uint16_t anchor_x,
    uint16_t anchor_y,
    uint16_t focus_x,
    uint16_t focus_y,
    bool rectangular) {
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  GhosttyPoint anchor_point = {
      .tag = GHOSTTY_POINT_TAG_VIEWPORT,
      .value = {.coordinate = {.x = anchor_x, .y = anchor_y}},
  };
  GhosttyPoint focus_point = {
      .tag = GHOSTTY_POINT_TAG_VIEWPORT,
      .value = {.coordinate = {.x = focus_x, .y = focus_y}},
  };
  GhosttyGridRef anchor = {0};
  GhosttyGridRef focus = {0};
  GhosttyResult result = ghostty_terminal_grid_ref(terminal, anchor_point, &anchor);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_grid_ref(terminal, focus_point, &focus);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  GhosttySelection selection = {0};
  selection.start = anchor;
  selection.end = focus;
  selection.rectangle = rectangular;
  return (int32_t)ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &selection);
}

// Selects whole rows of the screen, history included, from the first cell
// of `first` to the last cell of `last`, counted from the top of the history.
// Rows past the end are taken as the last row.
int32_t mux_ghostty_terminal_select_rows(
    mux_ghostty_terminal_t raw_terminal, uint32_t first, uint32_t last) {
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  uint16_t cols = 0;
  GhosttyResult result =
      ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  GhosttyTerminalScrollbar scrollbar = {0};
  result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_SCROLLBAR, &scrollbar);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  if (cols == 0 || scrollbar.total == 0 || scrollbar.total > UINT32_MAX ||
      first > last) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  uint32_t end = (uint32_t)(scrollbar.total - 1);
  if (last > end) last = end;
  if (first > last) first = last;
  GhosttyPoint first_point = {
      .tag = GHOSTTY_POINT_TAG_SCREEN,
      .value = {.coordinate = {.x = 0, .y = first}},
  };
  GhosttyPoint last_point = {
      .tag = GHOSTTY_POINT_TAG_SCREEN,
      .value = {.coordinate = {.x = (uint16_t)(cols - 1), .y = last}},
  };
  GhosttyGridRef first_ref = {0};
  GhosttyGridRef last_ref = {0};
  result = ghostty_terminal_grid_ref(terminal, first_point, &first_ref);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  result = ghostty_terminal_grid_ref(terminal, last_point, &last_ref);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  GhosttySelection selection = {0};
  selection.start = first_ref;
  selection.end = last_ref;
  selection.rectangle = false;
  return (int32_t)ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &selection);
}

// Selects the whole screen, history included, from its first cell to the
// last cell of its last row.
int32_t mux_ghostty_terminal_select_all(mux_ghostty_terminal_t raw_terminal) {
  return mux_ghostty_terminal_select_rows(raw_terminal, 0, UINT32_MAX);
}

int32_t mux_ghostty_terminal_clear_selection(
    mux_ghostty_terminal_t terminal) {
  return (int32_t)ghostty_terminal_set(
      (GhosttyTerminal)terminal, GHOSTTY_TERMINAL_OPT_SELECTION, NULL);
}

static void selection_gesture_impl_free(
    mux_ghostty_selection_gesture_impl_t *controller,
    GhosttyTerminal terminal) {
  if (controller == NULL) return;
  ghostty_selection_gesture_event_free(controller->autoscroll_tick);
  ghostty_selection_gesture_event_free(controller->release);
  ghostty_selection_gesture_event_free(controller->drag);
  ghostty_selection_gesture_event_free(controller->press);
  ghostty_selection_gesture_free(controller->gesture, terminal);
  free(controller);
}

int32_t mux_ghostty_selection_gesture_new(
    mux_ghostty_selection_gesture_t *out_gesture) {
  if (out_gesture == NULL) return (int32_t)GHOSTTY_INVALID_VALUE;
  *out_gesture = NULL;
  mux_ghostty_selection_gesture_impl_t *controller =
      calloc(1, sizeof(*controller));
  if (controller == NULL) return (int32_t)GHOSTTY_OUT_OF_MEMORY;

  GhosttyResult result =
      ghostty_selection_gesture_new(NULL, &controller->gesture);
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_new(
        NULL,
        &controller->press,
        GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_PRESS);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_new(
        NULL,
        &controller->drag,
        GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_DRAG);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_new(
        NULL,
        &controller->release,
        GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_RELEASE);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_new(
        NULL,
        &controller->autoscroll_tick,
        GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_AUTOSCROLL_TICK);
  }
  if (result != GHOSTTY_SUCCESS) {
    selection_gesture_impl_free(controller, NULL);
    return (int32_t)result;
  }
  *out_gesture = controller;
  return (int32_t)GHOSTTY_SUCCESS;
}

void mux_ghostty_selection_gesture_free(
    mux_ghostty_selection_gesture_t raw_controller,
    mux_ghostty_terminal_t raw_terminal) {
  selection_gesture_impl_free(
      (mux_ghostty_selection_gesture_impl_t *)raw_controller,
      (GhosttyTerminal)raw_terminal);
}

int32_t mux_ghostty_selection_gesture_reset(
    mux_ghostty_selection_gesture_t raw_controller,
    mux_ghostty_terminal_t raw_terminal) {
  mux_ghostty_selection_gesture_impl_t *controller = raw_controller;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (controller == NULL || terminal == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  ghostty_selection_gesture_reset(controller->gesture, terminal);
  return (int32_t)GHOSTTY_SUCCESS;
}

static GhosttyResult selection_gesture_status(
    mux_ghostty_selection_gesture_impl_t *controller,
    GhosttyTerminal terminal,
    mux_ghostty_selection_gesture_status_t *out_status) {
  if (out_status == NULL) return GHOSTTY_INVALID_VALUE;
  memset(out_status, 0, sizeof(*out_status));

  bool dragged = false;
  GhosttySelectionGestureAutoscroll autoscroll =
      GHOSTTY_SELECTION_GESTURE_AUTOSCROLL_NONE;
  GhosttyResult result = ghostty_selection_gesture_get(
      controller->gesture,
      terminal,
      GHOSTTY_SELECTION_GESTURE_DATA_CLICK_COUNT,
      &out_status->click_count);
  if (result != GHOSTTY_SUCCESS) return result;
  result = ghostty_selection_gesture_get(
      controller->gesture,
      terminal,
      GHOSTTY_SELECTION_GESTURE_DATA_DRAGGED,
      &dragged);
  if (result != GHOSTTY_SUCCESS) return result;
  result = ghostty_selection_gesture_get(
      controller->gesture,
      terminal,
      GHOSTTY_SELECTION_GESTURE_DATA_AUTOSCROLL,
      &autoscroll);
  if (result != GHOSTTY_SUCCESS) return result;

  GhosttySelection selection = {0};
  result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_SELECTION, &selection);
  if (result == GHOSTTY_SUCCESS) {
    out_status->has_selection = 1;
  } else if (result != GHOSTTY_NO_VALUE) {
    return result;
  }
  out_status->dragged = dragged ? 1 : 0;
  out_status->autoscroll = (uint8_t)autoscroll;
  return GHOSTTY_SUCCESS;
}

static GhosttyResult set_viewport_ref(
    GhosttyTerminal terminal,
    GhosttySelectionGestureEvent event,
    uint16_t x,
    uint16_t y) {
  GhosttyPoint point = {
      .tag = GHOSTTY_POINT_TAG_VIEWPORT,
      .value = {.coordinate = {.x = x, .y = y}},
  };
  GhosttyGridRef ref = {0};
  GhosttyResult result = ghostty_terminal_grid_ref(terminal, point, &ref);
  if (result != GHOSTTY_SUCCESS) return result;
  return ghostty_selection_gesture_event_set(
      event, GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &ref);
}

static GhosttyResult install_gesture_selection(
    GhosttyTerminal terminal,
    GhosttySelectionGesture gesture,
    GhosttySelectionGestureEvent event,
    bool clear_when_empty) {
  GhosttySelection selection = {0};
  GhosttyResult result = ghostty_selection_gesture_event(
      gesture, terminal, event, &selection);
  if (result == GHOSTTY_NO_VALUE) {
    if (!clear_when_empty) return GHOSTTY_SUCCESS;
    return ghostty_terminal_set(
        terminal, GHOSTTY_TERMINAL_OPT_SELECTION, NULL);
  }
  if (result != GHOSTTY_SUCCESS) return result;
  return ghostty_terminal_set(
      terminal, GHOSTTY_TERMINAL_OPT_SELECTION, &selection);
}

int32_t mux_ghostty_selection_gesture_press(
    mux_ghostty_selection_gesture_t raw_controller,
    mux_ghostty_terminal_t raw_terminal,
    uint16_t x,
    uint16_t y,
    double surface_x,
    double surface_y,
    uint64_t time_ns,
    double repeat_distance,
    uint64_t repeat_interval_ns,
    mux_ghostty_selection_gesture_status_t *out_status) {
  mux_ghostty_selection_gesture_impl_t *controller = raw_controller;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (controller == NULL || terminal == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  GhosttyResult result = set_viewport_ref(terminal, controller->press, x, y);
  GhosttySurfacePosition position = {.x = surface_x, .y = surface_y};
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_set(
        controller->press, GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &position);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_set(
        controller->press, GHOSTTY_SELECTION_GESTURE_EVENT_OPT_TIME_NS, &time_ns);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_set(
        controller->press,
        GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_DISTANCE,
        &repeat_distance);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_set(
        controller->press,
        GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_INTERVAL_NS,
        &repeat_interval_ns);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = install_gesture_selection(
        terminal, controller->gesture, controller->press, true);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = selection_gesture_status(controller, terminal, out_status);
  }
  return (int32_t)result;
}

static GhosttyResult set_drag_options(
    GhosttySelectionGestureEvent event,
    double surface_x,
    double surface_y,
    bool rectangular,
    uint32_t columns,
    uint32_t cell_width,
    uint32_t padding_left,
    uint32_t screen_height) {
  GhosttySurfacePosition position = {.x = surface_x, .y = surface_y};
  GhosttySelectionGestureGeometry geometry = {
      .columns = columns,
      .cell_width = cell_width,
      .padding_left = padding_left,
      .screen_height = screen_height,
  };
  GhosttyResult result = ghostty_selection_gesture_event_set(
      event, GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &position);
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_set(
        event, GHOSTTY_SELECTION_GESTURE_EVENT_OPT_RECTANGLE, &rectangular);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event_set(
        event, GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY, &geometry);
  }
  return result;
}

int32_t mux_ghostty_selection_gesture_drag(
    mux_ghostty_selection_gesture_t raw_controller,
    mux_ghostty_terminal_t raw_terminal,
    uint16_t x,
    uint16_t y,
    double surface_x,
    double surface_y,
    bool rectangular,
    uint32_t columns,
    uint32_t cell_width,
    uint32_t padding_left,
    uint32_t screen_height,
    mux_ghostty_selection_gesture_status_t *out_status) {
  mux_ghostty_selection_gesture_impl_t *controller = raw_controller;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (controller == NULL || terminal == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  GhosttyResult result = set_viewport_ref(terminal, controller->drag, x, y);
  if (result == GHOSTTY_SUCCESS) {
    result = set_drag_options(
        controller->drag,
        surface_x,
        surface_y,
        rectangular,
        columns,
        cell_width,
        padding_left,
        screen_height);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = install_gesture_selection(
        terminal, controller->gesture, controller->drag, true);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = selection_gesture_status(controller, terminal, out_status);
  }
  return (int32_t)result;
}

int32_t mux_ghostty_selection_gesture_release(
    mux_ghostty_selection_gesture_t raw_controller,
    mux_ghostty_terminal_t raw_terminal,
    bool has_point,
    uint16_t x,
    uint16_t y,
    mux_ghostty_selection_gesture_status_t *out_status) {
  mux_ghostty_selection_gesture_impl_t *controller = raw_controller;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (controller == NULL || terminal == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  GhosttyResult result = has_point
      ? set_viewport_ref(terminal, controller->release, x, y)
      : ghostty_selection_gesture_event_set(
            controller->release,
            GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF,
            NULL);
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_selection_gesture_event(
        controller->gesture, terminal, controller->release, NULL);
    if (result == GHOSTTY_NO_VALUE) result = GHOSTTY_SUCCESS;
  }
  if (result == GHOSTTY_SUCCESS) {
    result = selection_gesture_status(controller, terminal, out_status);
  }
  return (int32_t)result;
}

int32_t mux_ghostty_selection_gesture_autoscroll_tick(
    mux_ghostty_selection_gesture_t raw_controller,
    mux_ghostty_terminal_t raw_terminal,
    uint16_t viewport_x,
    uint16_t viewport_y,
    double surface_x,
    double surface_y,
    bool rectangular,
    uint32_t columns,
    uint32_t cell_width,
    uint32_t padding_left,
    uint32_t screen_height,
    mux_ghostty_selection_gesture_status_t *out_status) {
  mux_ghostty_selection_gesture_impl_t *controller = raw_controller;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (controller == NULL || terminal == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  GhosttyPointCoordinate viewport = {.x = viewport_x, .y = viewport_y};
  GhosttyResult result = ghostty_selection_gesture_event_set(
      controller->autoscroll_tick,
      GHOSTTY_SELECTION_GESTURE_EVENT_OPT_VIEWPORT,
      &viewport);
  if (result == GHOSTTY_SUCCESS) {
    result = set_drag_options(
        controller->autoscroll_tick,
        surface_x,
        surface_y,
        rectangular,
        columns,
        cell_width,
        padding_left,
        screen_height);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = install_gesture_selection(
        terminal, controller->gesture, controller->autoscroll_tick, false);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = selection_gesture_status(controller, terminal, out_status);
  }
  return (int32_t)result;
}

int32_t mux_ghostty_terminal_selected_text(
    mux_ghostty_terminal_t raw_terminal,
    uint8_t **out_bytes,
    size_t *out_len,
    bool *out_has_selection) {
  if (out_bytes == NULL || out_len == NULL || out_has_selection == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  *out_bytes = NULL;
  *out_len = 0;
  *out_has_selection = false;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  GhosttySelection selection = {0};
  GhosttyResult result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_SELECTION, &selection);
  if (result == GHOSTTY_NO_VALUE) return (int32_t)GHOSTTY_SUCCESS;
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;

  GhosttyFormatter formatter = NULL;
  result = ghostty_formatter_terminal_new(NULL, &formatter, terminal);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  GhosttyFormatterFormat emit = GHOSTTY_FORMATTER_FORMAT_PLAIN;
  bool unwrap = true;
  bool trim = true;
  result = ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_EMIT, &emit);
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_formatter_set(
        formatter, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_formatter_set(
        formatter, GHOSTTY_FORMATTER_OPT_TRIM, &trim);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_formatter_set(
        formatter, GHOSTTY_FORMATTER_OPT_SELECTION, &selection);
  }
  uint8_t *ghostty_bytes = NULL;
  size_t ghostty_len = 0;
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_formatter_format_alloc(
        formatter, NULL, &ghostty_bytes, &ghostty_len);
  }
  ghostty_formatter_free(formatter);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;

  uint8_t *copy = NULL;
  if (ghostty_len > 0) {
    copy = malloc(ghostty_len);
    if (copy == NULL) {
      ghostty_free(NULL, ghostty_bytes, ghostty_len);
      return (int32_t)GHOSTTY_OUT_OF_MEMORY;
    }
    memcpy(copy, ghostty_bytes, ghostty_len);
  }
  ghostty_free(NULL, ghostty_bytes, ghostty_len);
  *out_bytes = copy;
  *out_len = ghostty_len;
  *out_has_selection = true;
  return (int32_t)GHOSTTY_SUCCESS;
}

/* The whole screen as plain text, history included: one line per row, top
 * row first, soft wraps kept as line breaks so a line's index is its row. */
int32_t mux_ghostty_terminal_screen_text(
    mux_ghostty_terminal_t raw_terminal,
    uint8_t **out_bytes,
    size_t *out_len) {
  if (out_bytes == NULL || out_len == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  *out_bytes = NULL;
  *out_len = 0;
  GhosttyFormatter formatter = NULL;
  GhosttyResult result = ghostty_formatter_terminal_new(
      NULL, &formatter, (GhosttyTerminal)raw_terminal);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  GhosttyFormatterFormat emit = GHOSTTY_FORMATTER_FORMAT_PLAIN;
  bool unwrap = false;
  bool trim = true;
  result = ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_EMIT, &emit);
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_formatter_set(
        formatter, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap);
  }
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_formatter_set(
        formatter, GHOSTTY_FORMATTER_OPT_TRIM, &trim);
  }
  uint8_t *ghostty_bytes = NULL;
  size_t ghostty_len = 0;
  if (result == GHOSTTY_SUCCESS) {
    result = ghostty_formatter_format_alloc(
        formatter, NULL, &ghostty_bytes, &ghostty_len);
  }
  ghostty_formatter_free(formatter);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;

  uint8_t *copy = NULL;
  if (ghostty_len > 0) {
    copy = malloc(ghostty_len);
    if (copy == NULL) {
      ghostty_free(NULL, ghostty_bytes, ghostty_len);
      return (int32_t)GHOSTTY_OUT_OF_MEMORY;
    }
    memcpy(copy, ghostty_bytes, ghostty_len);
  }
  ghostty_free(NULL, ghostty_bytes, ghostty_len);
  *out_bytes = copy;
  *out_len = ghostty_len;
  return (int32_t)GHOSTTY_SUCCESS;
}

int32_t mux_ghostty_terminal_encode_paste(
    mux_ghostty_terminal_t raw_terminal,
    const uint8_t *bytes,
    size_t len,
    uint8_t **out_bytes,
    size_t *out_len) {
  if ((len > 0 && bytes == NULL) || out_bytes == NULL || out_len == NULL ||
      len > SIZE_MAX - 12) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  *out_bytes = NULL;
  *out_len = 0;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  GhosttyTerminalModeConfig mode = {
      .mode = GHOSTTY_MODE_BRACKETED_PASTE,
      .value = false,
  };
  GhosttyResult result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_MODE, &mode);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;

  char *scratch = malloc(len == 0 ? 1 : len);
  if (scratch == NULL) return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  if (len > 0) memcpy(scratch, bytes, len);
  size_t capacity = len + 12;
  uint8_t *encoded = malloc(capacity == 0 ? 1 : capacity);
  if (encoded == NULL) {
    free(scratch);
    return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  }
  size_t written = 0;
  result = ghostty_paste_encode(
      scratch, len, mode.value, encoded, capacity, &written);
  free(scratch);
  if (result != GHOSTTY_SUCCESS) {
    free(encoded);
    return (int32_t)result;
  }
  *out_bytes = encoded;
  *out_len = written;
  return (int32_t)GHOSTTY_SUCCESS;
}

/* The rows that begin a shell prompt, counted from the top of the history,
 * as the shell marked them with OSC 133. The caller frees *out_rows with
 * mux_ghostty_buffer_free. */
int32_t mux_ghostty_terminal_prompt_rows(
    mux_ghostty_terminal_t raw_terminal,
    uint32_t **out_rows,
    size_t *out_len) {
  if (out_rows == NULL || out_len == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  *out_rows = NULL;
  *out_len = 0;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  GhosttyTerminalScrollbar scrollbar = {0};
  GhosttyResult result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_SCROLLBAR, &scrollbar);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  if (scrollbar.total == 0 || scrollbar.total > UINT32_MAX) {
    return (int32_t)GHOSTTY_SUCCESS;
  }
  uint32_t *rows = NULL;
  size_t len = 0;
  size_t capacity = 0;
  for (uint32_t y = 0; y < (uint32_t)scrollbar.total; y++) {
    GhosttyPoint point = {
        .tag = GHOSTTY_POINT_TAG_SCREEN,
        .value = {.coordinate = {.x = 0, .y = y}},
    };
    GhosttyGridRef ref = {0};
    if (ghostty_terminal_grid_ref(terminal, point, &ref) != GHOSTTY_SUCCESS) {
      continue;
    }
    GhosttyRow row = 0;
    if (ghostty_grid_ref_row(&ref, &row) != GHOSTTY_SUCCESS) continue;
    GhosttyRowSemanticPrompt prompt = GHOSTTY_ROW_SEMANTIC_NONE;
    if (ghostty_row_get(row, GHOSTTY_ROW_DATA_SEMANTIC_PROMPT, &prompt) !=
            GHOSTTY_SUCCESS ||
        prompt != GHOSTTY_ROW_SEMANTIC_PROMPT) {
      continue;
    }
    if (len == capacity) {
      size_t grown = capacity == 0 ? 64 : capacity * 2;
      uint32_t *bigger = realloc(rows, grown * sizeof(uint32_t));
      if (bigger == NULL) {
        free(rows);
        return (int32_t)GHOSTTY_OUT_OF_MEMORY;
      }
      rows = bigger;
      capacity = grown;
    }
    rows[len++] = y;
  }
  *out_rows = rows;
  *out_len = len;
  return (int32_t)GHOSTTY_SUCCESS;
}

static size_t mux_utf8_encode(uint32_t codepoint, uint8_t *out) {
  if (codepoint < 0x80) {
    out[0] = (uint8_t)codepoint;
    return 1;
  }
  if (codepoint < 0x800) {
    out[0] = (uint8_t)(0xC0 | (codepoint >> 6));
    out[1] = (uint8_t)(0x80 | (codepoint & 0x3F));
    return 2;
  }
  if (codepoint < 0x10000) {
    out[0] = (uint8_t)(0xE0 | (codepoint >> 12));
    out[1] = (uint8_t)(0x80 | ((codepoint >> 6) & 0x3F));
    out[2] = (uint8_t)(0x80 | (codepoint & 0x3F));
    return 3;
  }
  out[0] = (uint8_t)(0xF0 | (codepoint >> 18));
  out[1] = (uint8_t)(0x80 | ((codepoint >> 12) & 0x3F));
  out[2] = (uint8_t)(0x80 | ((codepoint >> 6) & 0x3F));
  out[3] = (uint8_t)(0x80 | (codepoint & 0x3F));
  return 4;
}

/* One row of the screen as UTF-8 text, counted from the top of the history:
 * a space for each empty cell, nothing for the tail of a wide character,
 * trailing spaces left on. The caller frees *out_bytes with
 * mux_ghostty_buffer_free. */
int32_t mux_ghostty_terminal_row_text(
    mux_ghostty_terminal_t raw_terminal,
    uint32_t y,
    uint8_t **out_bytes,
    size_t *out_len) {
  if (out_bytes == NULL || out_len == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  *out_bytes = NULL;
  *out_len = 0;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  uint16_t cols = 0;
  GhosttyResult result =
      ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_COLS, &cols);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  size_t capacity = (size_t)cols * 4 * 16 + 1;
  uint8_t *text = malloc(capacity);
  if (text == NULL) return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  size_t len = 0;
  uint32_t graphemes[16];
  for (uint16_t x = 0; x < cols; x++) {
    GhosttyPoint point = {
        .tag = GHOSTTY_POINT_TAG_SCREEN,
        .value = {.coordinate = {.x = x, .y = y}},
    };
    GhosttyGridRef ref = {0};
    result = ghostty_terminal_grid_ref(terminal, point, &ref);
    if (result != GHOSTTY_SUCCESS) {
      free(text);
      return (int32_t)result;
    }
    GhosttyCell cell = 0;
    GhosttyCellWide wide = GHOSTTY_CELL_WIDE_NARROW;
    if (ghostty_grid_ref_cell(&ref, &cell) == GHOSTTY_SUCCESS &&
        ghostty_cell_get(cell, GHOSTTY_CELL_DATA_WIDE, &wide) == GHOSTTY_SUCCESS &&
        (wide == GHOSTTY_CELL_WIDE_SPACER_TAIL ||
         wide == GHOSTTY_CELL_WIDE_SPACER_HEAD)) {
      continue;
    }
    size_t count = 0;
    if (ghostty_grid_ref_graphemes(&ref, graphemes, 16, &count) !=
            GHOSTTY_SUCCESS ||
        count == 0) {
      text[len++] = ' ';
      continue;
    }
    for (size_t i = 0; i < count && len + 4 < capacity; i++) {
      len += mux_utf8_encode(graphemes[i], text + len);
    }
  }
  *out_bytes = text;
  *out_len = len;
  return (int32_t)GHOSTTY_SUCCESS;
}

void mux_ghostty_buffer_free(uint8_t *bytes) {
  free(bytes);
}

void mux_ghostty_terminal_scroll_viewport(
    mux_ghostty_terminal_t raw_terminal,
    uint8_t tag,
    int64_t value) {
  GhosttyTerminalScrollViewport scroll;
  memset(&scroll, 0, sizeof(scroll));
  switch (tag) {
    case 0:
      scroll.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_TOP;
      break;
    case 1:
      scroll.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM;
      break;
    case 2:
      scroll.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA;
      scroll.value.delta = (intptr_t)value;
      break;
    default:
      return;
  }
  ghostty_terminal_scroll_viewport((GhosttyTerminal)raw_terminal, scroll);
}

int32_t mux_ghostty_key_encoder_new(
    mux_ghostty_key_encoder_t *out_encoder) {
  if (out_encoder == NULL) return (int32_t)GHOSTTY_INVALID_VALUE;
  *out_encoder = NULL;
  mux_ghostty_key_encoder_impl_t *input =
      calloc(1, sizeof(mux_ghostty_key_encoder_impl_t));
  if (input == NULL) return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  GhosttyResult result = ghostty_key_encoder_new(NULL, &input->encoder);
  if (result != GHOSTTY_SUCCESS) {
    free(input);
    return (int32_t)result;
  }
  result = ghostty_key_event_new(NULL, &input->event);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_key_encoder_free(input->encoder);
    free(input);
    return (int32_t)result;
  }
  *out_encoder = input;
  return (int32_t)GHOSTTY_SUCCESS;
}

void mux_ghostty_key_encoder_free(mux_ghostty_key_encoder_t raw_encoder) {
  mux_ghostty_key_encoder_impl_t *input = raw_encoder;
  if (input == NULL) return;
  ghostty_key_event_free(input->event);
  ghostty_key_encoder_free(input->encoder);
  free(input);
}

static GhosttyKey mux_ghostty_key(uint8_t tag, uint8_t function_number) {
  switch (tag) {
    case 1: return GHOSTTY_KEY_BACKSPACE;
    case 2: return GHOSTTY_KEY_ENTER;
    case 3: return GHOSTTY_KEY_TAB;
    case 4: return GHOSTTY_KEY_SPACE;
    case 5: return GHOSTTY_KEY_DELETE;
    case 6: return GHOSTTY_KEY_INSERT;
    case 7: return GHOSTTY_KEY_HOME;
    case 8: return GHOSTTY_KEY_END;
    case 9: return GHOSTTY_KEY_PAGE_UP;
    case 10: return GHOSTTY_KEY_PAGE_DOWN;
    case 11: return GHOSTTY_KEY_ARROW_UP;
    case 12: return GHOSTTY_KEY_ARROW_DOWN;
    case 13: return GHOSTTY_KEY_ARROW_LEFT;
    case 14: return GHOSTTY_KEY_ARROW_RIGHT;
    case 15: return GHOSTTY_KEY_ESCAPE;
    case 16:
      if (function_number >= 1 && function_number <= 25) {
        return (GhosttyKey)(GHOSTTY_KEY_F1 + function_number - 1);
      }
      return GHOSTTY_KEY_UNIDENTIFIED;
    case 17: return GHOSTTY_KEY_NUMPAD_ENTER;
    case 18: return GHOSTTY_KEY_BACKQUOTE;
    case 19: return GHOSTTY_KEY_BACKSLASH;
    case 20: return GHOSTTY_KEY_BRACKET_LEFT;
    case 21: return GHOSTTY_KEY_BRACKET_RIGHT;
    case 22: return GHOSTTY_KEY_COMMA;
    case 23:
      if (function_number <= 9) {
        return (GhosttyKey)(GHOSTTY_KEY_DIGIT_0 + function_number);
      }
      return GHOSTTY_KEY_UNIDENTIFIED;
    case 24: return GHOSTTY_KEY_EQUAL;
    case 25:
      if (function_number < 26) {
        return (GhosttyKey)(GHOSTTY_KEY_A + function_number);
      }
      return GHOSTTY_KEY_UNIDENTIFIED;
    case 26: return GHOSTTY_KEY_MINUS;
    case 27: return GHOSTTY_KEY_PERIOD;
    case 28: return GHOSTTY_KEY_QUOTE;
    case 29: return GHOSTTY_KEY_SEMICOLON;
    case 30: return GHOSTTY_KEY_SLASH;
    case 31: return GHOSTTY_KEY_INTL_BACKSLASH;
    case 32: return GHOSTTY_KEY_INTL_RO;
    case 33: return GHOSTTY_KEY_INTL_YEN;
    default: return GHOSTTY_KEY_UNIDENTIFIED;
  }
}

int32_t mux_ghostty_key_encoder_encode(
    mux_ghostty_key_encoder_t raw_encoder,
    mux_ghostty_terminal_t raw_terminal,
    uint8_t action,
    uint8_t key_tag,
    uint8_t function_number,
    uint16_t modifiers,
    uint16_t consumed_modifiers,
    const uint8_t *utf8,
    size_t utf8_len,
    uint32_t unshifted_codepoint,
    bool composing,
    uint8_t *out_bytes,
    size_t out_capacity,
    size_t *out_len) {
  mux_ghostty_key_encoder_impl_t *input = raw_encoder;
  if (input == NULL || raw_terminal == NULL || out_len == NULL ||
      (utf8_len > 0 && utf8 == NULL) ||
      (out_capacity > 0 && out_bytes == NULL) || action > 2) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  ghostty_key_encoder_set_from_terminal(
      input->encoder, (GhosttyTerminal)raw_terminal);
  GhosttyOptionAsAlt option_as_alt = GHOSTTY_OPTION_AS_ALT_TRUE;
  ghostty_key_encoder_set(
      input->encoder,
      GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
      &option_as_alt);
  ghostty_key_event_set_action(input->event, (GhosttyKeyAction)action);
  ghostty_key_event_set_key(
      input->event, mux_ghostty_key(key_tag, function_number));
  ghostty_key_event_set_mods(input->event, modifiers);
  ghostty_key_event_set_consumed_mods(input->event, consumed_modifiers);
  ghostty_key_event_set_composing(input->event, composing);
  GhosttyString utf8_str = {
      .ptr = utf8_len == 0 ? NULL : utf8,
      .len = utf8_len,
  };
  ghostty_key_event_set_utf8(input->event, utf8_str);
  ghostty_key_event_set_unshifted_codepoint(
      input->event, unshifted_codepoint);
  return (int32_t)ghostty_key_encoder_encode(
      input->encoder,
      input->event,
      out_bytes,
      out_capacity,
      out_len);
}

int32_t mux_ghostty_mouse_encoder_new(
    mux_ghostty_mouse_encoder_t *out_encoder) {
  if (out_encoder == NULL) return (int32_t)GHOSTTY_INVALID_VALUE;
  *out_encoder = NULL;
  mux_ghostty_mouse_encoder_impl_t *input = calloc(1, sizeof(*input));
  if (input == NULL) return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  GhosttyResult result = ghostty_mouse_encoder_new(NULL, &input->encoder);
  if (result != GHOSTTY_SUCCESS) {
    free(input);
    return (int32_t)result;
  }
  result = ghostty_mouse_event_new(NULL, &input->event);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_mouse_encoder_free(input->encoder);
    free(input);
    return (int32_t)result;
  }
  bool track_last_cell = true;
  ghostty_mouse_encoder_set(
      input->encoder,
      GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL,
      &track_last_cell);
  *out_encoder = input;
  return (int32_t)GHOSTTY_SUCCESS;
}

void mux_ghostty_mouse_encoder_free(mux_ghostty_mouse_encoder_t raw_encoder) {
  mux_ghostty_mouse_encoder_impl_t *input = raw_encoder;
  if (input == NULL) return;
  ghostty_mouse_event_free(input->event);
  ghostty_mouse_encoder_free(input->encoder);
  free(input);
}

int32_t mux_ghostty_mouse_encoder_encode(
    mux_ghostty_mouse_encoder_t raw_encoder,
    mux_ghostty_terminal_t raw_terminal,
    uint8_t action,
    uint8_t button,
    uint16_t modifiers,
    float x,
    float y,
    uint32_t screen_width,
    uint32_t screen_height,
    uint32_t cell_width,
    uint32_t cell_height,
    uint32_t padding_top,
    uint32_t padding_bottom,
    uint32_t padding_right,
    uint32_t padding_left,
    bool any_button_pressed,
    uint8_t *out_bytes,
    size_t out_capacity,
    size_t *out_len) {
  mux_ghostty_mouse_encoder_impl_t *input = raw_encoder;
  if (input == NULL || raw_terminal == NULL || action > 2 || button > 11 ||
      cell_width == 0 || cell_height == 0 || out_len == NULL ||
      (out_capacity > 0 && out_bytes == NULL)) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  ghostty_mouse_encoder_set_from_terminal(
      input->encoder, (GhosttyTerminal)raw_terminal);
  GhosttyMouseEncoderSize size = {
      .size = sizeof(GhosttyMouseEncoderSize),
      .screen_width = screen_width,
      .screen_height = screen_height,
      .cell_width = cell_width,
      .cell_height = cell_height,
      .padding_top = padding_top,
      .padding_bottom = padding_bottom,
      .padding_right = padding_right,
      .padding_left = padding_left,
  };
  ghostty_mouse_encoder_set(
      input->encoder, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size);
  ghostty_mouse_encoder_set(
      input->encoder,
      GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
      &any_button_pressed);
  ghostty_mouse_event_set_action(input->event, (GhosttyMouseAction)action);
  if (button == 0) {
    ghostty_mouse_event_clear_button(input->event);
  } else {
    ghostty_mouse_event_set_button(input->event, (GhosttyMouseButton)button);
  }
  ghostty_mouse_event_set_mods(input->event, modifiers);
  ghostty_mouse_event_set_position(
      input->event, (GhosttyMousePosition){.x = x, .y = y});
  return (int32_t)ghostty_mouse_encoder_encode(
      input->encoder,
      input->event,
      out_bytes,
      out_capacity,
      out_len);
}

int32_t mux_ghostty_terminal_snapshot(
    mux_ghostty_terminal_t terminal,
    uint8_t **out_bytes,
    size_t *out_len) {
  return (int32_t)ghostty_snapshot_encode_alloc(
      (GhosttyTerminal)terminal,
      NULL,
      out_bytes,
      out_len);
}

void mux_ghostty_snapshot_free(uint8_t *bytes, size_t len) {
  ghostty_free(NULL, bytes, len);
}

int32_t mux_ghostty_renderer_new(mux_ghostty_renderer_t *out_renderer) {
  mux_ghostty_renderer_impl_t *renderer =
      calloc(1, sizeof(mux_ghostty_renderer_impl_t));
  if (renderer == NULL) {
    return (int32_t)GHOSTTY_OUT_OF_MEMORY;
  }

  GhosttyResult result = ghostty_render_state_new(NULL, &renderer->state);
  if (result != GHOSTTY_SUCCESS) {
    free(renderer);
    return (int32_t)result;
  }
  result = ghostty_render_state_row_iterator_new(NULL, &renderer->rows);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_render_state_free(renderer->state);
    free(renderer);
    return (int32_t)result;
  }
  result = ghostty_render_state_row_cells_new(NULL, &renderer->cells);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_render_state_row_iterator_free(renderer->rows);
    ghostty_render_state_free(renderer->state);
    free(renderer);
    return (int32_t)result;
  }
  result = ghostty_render_state_image_iterator_new(NULL, &renderer->images);
  if (result != GHOSTTY_SUCCESS) {
    ghostty_render_state_row_cells_free(renderer->cells);
    ghostty_render_state_row_iterator_free(renderer->rows);
    ghostty_render_state_free(renderer->state);
    free(renderer);
    return (int32_t)result;
  }

  *out_renderer = renderer;
  return (int32_t)GHOSTTY_SUCCESS;
}

void mux_ghostty_renderer_free(mux_ghostty_renderer_t raw_renderer) {
  mux_ghostty_renderer_impl_t *renderer = raw_renderer;
  if (renderer == NULL) {
    return;
  }
  ghostty_render_state_image_iterator_free(renderer->images);
  ghostty_render_state_row_cells_free(renderer->cells);
  ghostty_render_state_row_iterator_free(renderer->rows);
  ghostty_render_state_free(renderer->state);
  free(renderer->placements);
  free(renderer->row_metadata);
  free(renderer->cell_storage);
  free(renderer->text);
  free(renderer);
}

void mux_ghostty_render_frame_free(mux_ghostty_render_frame_t *frame) {
  if (frame == NULL) {
    return;
  }
  // Frame storage is borrowed from the renderer and remains valid until the
  // next frame call. Releasing a frame only invalidates the caller's view.
  memset(frame, 0, sizeof(*frame));
}

static bool same_rgb(GhosttyColorRgb a, GhosttyColorRgb b) {
  return a.r == b.r && a.g == b.g && a.b == b.b;
}

/* With keep_clean_rows, the caller still holds the cells of the previous
 * frame, so rows libghostty has not changed since are left out and only the
 * changed rows are written; each row says which it was. */
int32_t mux_ghostty_renderer_frame(
    mux_ghostty_renderer_t raw_renderer,
    mux_ghostty_terminal_t raw_terminal,
    bool keep_clean_rows,
    mux_ghostty_render_frame_t *out_frame) {
  mux_ghostty_renderer_impl_t *renderer = raw_renderer;
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (renderer == NULL || terminal == NULL || out_frame == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }

  mux_ghostty_render_frame_t frame;
  memset(&frame, 0, sizeof(frame));
  renderer->drawn = true;
  const uint64_t now = now_ms();
  uint64_t redraw_at = 0;

  /* A program that holds the screen too long is drawn anyway. */
  if (renderer->held &&
      now - renderer->held_since_ms >= MUX_GHOSTTY_HOLD_LIMIT_MS) {
    GhosttyTerminalModeConfig mode = {
        .mode = GHOSTTY_MODE_SYNCHRONIZED_OUTPUT,
        .value = false,
    };
    (void)ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_MODE, &mode);
    renderer->held = false;
  }

  GhosttyResult result = GHOSTTY_SUCCESS;
  if (renderer->held) {
    /* The render state still holds what was on screen as the hold began. */
    frame.held = 1;
    redraw_at = renderer->held_since_ms + MUX_GHOSTTY_HOLD_LIMIT_MS;
  } else {
    /* Animated images move on to the frame now due before the screen is
     * read, so the update sees their new pixels. */
    GhosttyKittyGraphics graphics = NULL;
    uint64_t next_frame_at = 0;
    if (ghostty_terminal_get(
            terminal, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &graphics) ==
            GHOSTTY_SUCCESS &&
        graphics != NULL &&
        ghostty_kitty_graphics_animation_tick(graphics, now, &next_frame_at) ==
            GHOSTTY_SUCCESS) {
      redraw_at = next_frame_at > now ? next_frame_at : now + 1;
    }
    result = ghostty_render_state_update(renderer->state, terminal);
    if (result != GHOSTTY_SUCCESS) {
      return (int32_t)result;
    }
  }
  if (redraw_at != 0) {
    const uint64_t wait = redraw_at > now ? redraw_at - now : 1;
    frame.redraw_in_ms = wait > UINT32_MAX ? UINT32_MAX : (uint32_t)wait;
  }

  uint64_t placements_generation = 0;
  result = ghostty_render_state_get(
      renderer->state,
      GHOSTTY_RENDER_STATE_DATA_IMAGE_PLACEMENTS_GENERATION,
      &placements_generation);
  if (result != GHOSTTY_SUCCESS) {
    return (int32_t)result;
  }
  frame.images_changed =
      (!renderer->has_placements_generation ||
       placements_generation != renderer->placements_generation)
          ? 1
          : 0;
  renderer->has_placements_generation = true;
  renderer->placements_generation = placements_generation;

  GhosttyRenderStateDirty dirty = GHOSTTY_RENDER_STATE_DIRTY_FALSE;
  result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_DIRTY, &dirty);
  if (result != GHOSTTY_SUCCESS) goto error;
  frame.dirty = (uint8_t)dirty;

  result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_COLS, &frame.cols);
  if (result != GHOSTTY_SUCCESS) goto error;
  result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_ROWS, &frame.rows);
  if (result != GHOSTTY_SUCCESS) goto error;

  GhosttyTerminalScrollbar scrollbar = {0};
  result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_SCROLLBAR, &scrollbar);
  if (result != GHOSTTY_SUCCESS) goto error;
  frame.scroll_total = scrollbar.total;
  frame.scroll_offset = scrollbar.offset;
  frame.scroll_len = scrollbar.len;

  GhosttyRenderStateColors colors = GHOSTTY_INIT_SIZED(GhosttyRenderStateColors);
  result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_COLORS, &colors);
  if (result != GHOSTTY_SUCCESS) goto error;
  frame.background = to_mux_rgb(colors.background);
  frame.foreground = to_mux_rgb(colors.foreground);
  /* Cells without a colour of their own take the defaults, and a program can
   * change those (OSC 10/11) without marking a row dirty. */
  const bool colors_changed =
      !renderer->has_last_colors ||
      !same_rgb(renderer->last_background, colors.background) ||
      !same_rgb(renderer->last_foreground, colors.foreground);
  const bool rebuild_all = !keep_clean_rows || colors_changed ||
                           dirty == GHOSTTY_RENDER_STATE_DIRTY_FULL;
  frame.cursor_color = to_mux_rgb(
      colors.cursor_has_value ? colors.cursor : colors.foreground);

  bool cursor_in_viewport = false;
  bool cursor_visible = false;
  bool cursor_blinking = false;
  result = ghostty_render_state_get(
      renderer->state,
      GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE,
      &cursor_in_viewport);
  if (result != GHOSTTY_SUCCESS) goto error;
  result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE,
      &cursor_visible);
  if (result != GHOSTTY_SUCCESS) goto error;
  result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_CURSOR_BLINKING,
      &cursor_blinking);
  if (result != GHOSTTY_SUCCESS) goto error;
  frame.cursor_has_value = cursor_in_viewport ? 1 : 0;
  frame.cursor_visible = cursor_visible ? 1 : 0;
  frame.cursor_blinking = cursor_blinking ? 1 : 0;
  if (cursor_in_viewport) {
    GhosttyCursorStyle cursor_style;
    result = ghostty_render_state_get(
        renderer->state, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X,
        &frame.cursor_x);
    if (result != GHOSTTY_SUCCESS) goto error;
    result = ghostty_render_state_get(
        renderer->state, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y,
        &frame.cursor_y);
    if (result != GHOSTTY_SUCCESS) goto error;
    result = ghostty_render_state_get(
        renderer->state, GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE,
        &cursor_style);
    if (result != GHOSTTY_SUCCESS) goto error;
    frame.cursor_style = (uint8_t)cursor_style;
  }

  const size_t cell_count = (size_t)frame.cols * (size_t)frame.rows;
  if (!ensure_array_capacity(
          (void **)&renderer->row_metadata,
          &renderer->row_capacity,
          frame.rows,
          sizeof(*renderer->row_metadata)) ||
      !ensure_array_capacity(
          (void **)&renderer->cell_storage,
          &renderer->cell_capacity,
          cell_count,
          sizeof(*renderer->cell_storage))) {
    result = GHOSTTY_OUT_OF_MEMORY;
    goto error;
  }
  frame.row_metadata = renderer->row_metadata;
  frame.cells = renderer->cell_storage;
  frame.text = renderer->text;
  if (frame.rows > 0) {
    memset(frame.row_metadata, 0, frame.rows * sizeof(*frame.row_metadata));
  }

  result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
      &renderer->rows);
  if (result != GHOSTTY_SUCCESS) goto error;

  uint16_t y = 0;
  while (y < frame.rows && ghostty_render_state_row_iterator_next(renderer->rows)) {
    mux_ghostty_render_row_t *out_row = &frame.row_metadata[y];
    bool row_dirty = false;
    GhosttyRow raw_row = 0;
    result = ghostty_render_state_row_get(
        renderer->rows, GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY, &row_dirty);
    if (result != GHOSTTY_SUCCESS) goto error;
    result = ghostty_render_state_row_get(
        renderer->rows, GHOSTTY_RENDER_STATE_ROW_DATA_RAW, &raw_row);
    if (result != GHOSTTY_SUCCESS) goto error;
    out_row->dirty = row_dirty ? 1 : 0;

    bool wrapped = false;
    bool continuation = false;
    result = ghostty_row_get(raw_row, GHOSTTY_ROW_DATA_WRAP, &wrapped);
    if (result != GHOSTTY_SUCCESS) goto error;
    result = ghostty_row_get(
        raw_row, GHOSTTY_ROW_DATA_WRAP_CONTINUATION, &continuation);
    if (result != GHOSTTY_SUCCESS) goto error;
    out_row->wrapped = wrapped ? 1 : 0;
    out_row->continuation = continuation ? 1 : 0;
    if (!rebuild_all && !row_dirty) {
      y++;
      continue;
    }
    out_row->rebuilt = 1;
    memset(&frame.cells[(size_t)y * frame.cols], 0,
           frame.cols * sizeof(*frame.cells));

    result = ghostty_render_state_row_get(
        renderer->rows, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
        &renderer->cells);
    if (result != GHOSTTY_SUCCESS) goto error;

    uint16_t x = 0;
    while (x < frame.cols && ghostty_render_state_row_cells_next(renderer->cells)) {
      mux_ghostty_render_cell_t *out_cell =
          &frame.cells[(size_t)y * frame.cols + x];
      GhosttyCell raw_cell = 0;
      GhosttyStyle style = {0};
      result = ghostty_render_state_row_cells_get(
          renderer->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW,
          &raw_cell);
      if (result != GHOSTTY_SUCCESS) goto error;
      result = ghostty_render_state_row_cells_get(
          renderer->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
          &style);
      if (result != GHOSTTY_SUCCESS) goto error;

      GhosttyColorRgb foreground = colors.foreground;
      GhosttyColorRgb background = colors.background;
      GhosttyResult color_result = ghostty_render_state_row_cells_get(
          renderer->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
          &foreground);
      if (color_result != GHOSTTY_SUCCESS &&
          color_result != GHOSTTY_NO_VALUE) {
        result = color_result;
        goto error;
      }
      color_result = ghostty_render_state_row_cells_get(
          renderer->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
          &background);
      if (color_result != GHOSTTY_SUCCESS &&
          color_result != GHOSTTY_NO_VALUE) {
        result = color_result;
        goto error;
      }
      if (style.flags & GHOSTTY_STYLE_FLAG_INVERSE) {
        GhosttyColorRgb swap = foreground;
        foreground = background;
        background = swap;
      }
      if (style.flags & GHOSTTY_STYLE_FLAG_INVISIBLE) {
        foreground = background;
      }
      out_cell->foreground = to_mux_rgb(foreground);
      out_cell->background = to_mux_rgb(background);
      out_cell->underline_color = to_mux_rgb(resolve_style_color(
          style.underline_color, &colors, foreground));

      if (style.flags & GHOSTTY_STYLE_FLAG_BOLD) out_cell->flags |= MUX_GHOSTTY_CELL_BOLD;
      if (style.flags & GHOSTTY_STYLE_FLAG_ITALIC) out_cell->flags |= MUX_GHOSTTY_CELL_ITALIC;
      if (style.flags & GHOSTTY_STYLE_FLAG_FAINT) out_cell->flags |= MUX_GHOSTTY_CELL_FAINT;
      if (style.flags & GHOSTTY_STYLE_FLAG_BLINK) out_cell->flags |= MUX_GHOSTTY_CELL_BLINK;
      if (style.flags & GHOSTTY_STYLE_FLAG_INVERSE) out_cell->flags |= MUX_GHOSTTY_CELL_INVERSE;
      if (style.flags & GHOSTTY_STYLE_FLAG_INVISIBLE) out_cell->flags |= MUX_GHOSTTY_CELL_INVISIBLE;
      if (style.flags & GHOSTTY_STYLE_FLAG_STRIKETHROUGH) out_cell->flags |= MUX_GHOSTTY_CELL_STRIKETHROUGH;
      if (style.flags & GHOSTTY_STYLE_FLAG_OVERLINE) out_cell->flags |= MUX_GHOSTTY_CELL_OVERLINE;
      out_cell->underline = (uint8_t)GHOSTTY_STYLE_UNDERLINE(style);

      GhosttyCellWide width = GHOSTTY_CELL_WIDE_NARROW;
      GhosttyCellSemanticContent semantic = GHOSTTY_CELL_SEMANTIC_OUTPUT;
      bool hyperlink = false;
      result = ghostty_cell_get(raw_cell, GHOSTTY_CELL_DATA_WIDE, &width);
      if (result != GHOSTTY_SUCCESS) goto error;
      result = ghostty_cell_get(
          raw_cell, GHOSTTY_CELL_DATA_SEMANTIC_CONTENT, &semantic);
      if (result != GHOSTTY_SUCCESS) goto error;
      result = ghostty_cell_get(
          raw_cell, GHOSTTY_CELL_DATA_HAS_HYPERLINK, &hyperlink);
      if (result != GHOSTTY_SUCCESS) goto error;
      out_cell->width = (uint8_t)width;
      out_cell->semantic = (uint8_t)semantic;

      bool selected = false;
      result = ghostty_render_state_row_cells_get(
          renderer->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_SELECTED,
          &selected);
      if (result != GHOSTTY_SUCCESS) goto error;
      out_cell->selected = selected ? 1 : 0;

      GhosttyBuffer text = {0};
      result = ghostty_render_state_row_cells_get(
          renderer->cells,
          GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
          &text);
      if (result == GHOSTTY_OUT_OF_SPACE) {
        const size_t required = frame.text_len + text.len;
        if (required > UINT32_MAX ||
            !ensure_text_capacity(
                &renderer->text, &renderer->text_capacity, required)) {
          result = GHOSTTY_OUT_OF_MEMORY;
          goto error;
        }
        frame.text = renderer->text;
        text.ptr = frame.text + frame.text_len;
        text.cap = renderer->text_capacity - frame.text_len;
        result = ghostty_render_state_row_cells_get(
            renderer->cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
            &text);
      }
      if (result != GHOSTTY_SUCCESS) goto error;
      if (text.len > 0) {
        out_cell->text_offset = (uint32_t)frame.text_len;
        out_cell->text_len = (uint32_t)text.len;
        frame.text_len += text.len;
      }

      if (hyperlink) {
        GhosttyPoint point = {
            .tag = GHOSTTY_POINT_TAG_VIEWPORT,
            .value = {.coordinate = {.x = x, .y = y}},
        };
        GhosttyGridRef ref = {0};
        result = ghostty_terminal_grid_ref(terminal, point, &ref);
        if (result != GHOSTTY_SUCCESS) goto error;

        size_t uri_len = 0;
        result = ghostty_grid_ref_hyperlink_uri(&ref, NULL, 0, &uri_len);
        if (result != GHOSTTY_SUCCESS && result != GHOSTTY_OUT_OF_SPACE) {
          goto error;
        }
        if (uri_len > 0) {
          const size_t required = frame.text_len + uri_len;
          if (required > UINT32_MAX ||
              !ensure_text_capacity(
                  &renderer->text, &renderer->text_capacity, required)) {
            result = GHOSTTY_OUT_OF_MEMORY;
            goto error;
          }
          frame.text = renderer->text;
          size_t written = 0;
          result = ghostty_grid_ref_hyperlink_uri(
              &ref,
              frame.text + frame.text_len,
              renderer->text_capacity - frame.text_len,
              &written);
          if (result != GHOSTTY_SUCCESS) goto error;
          if (written > uri_len) {
            result = GHOSTTY_INVALID_VALUE;
            goto error;
          }
          out_cell->hyperlink_offset = (uint32_t)frame.text_len;
          out_cell->hyperlink_len = (uint32_t)written;
          frame.text_len += written;
        }
      }
      x++;
    }

    bool clean_row = false;
    result = ghostty_render_state_row_set(
        renderer->rows, GHOSTTY_RENDER_STATE_ROW_OPT_DIRTY, &clean_row);
    if (result != GHOSTTY_SUCCESS) goto error;
    y++;
  }
  /* Rows the iterator did not reach are blank rather than kept. */
  for (; y < frame.rows; y++) {
    frame.row_metadata[y].rebuilt = 1;
    memset(&frame.cells[(size_t)y * frame.cols], 0,
           frame.cols * sizeof(*frame.cells));
  }

  GhosttyRenderStateDirty clean = GHOSTTY_RENDER_STATE_DIRTY_FALSE;
  result = ghostty_render_state_set(
      renderer->state, GHOSTTY_RENDER_STATE_OPT_DIRTY, &clean);
  if (result != GHOSTTY_SUCCESS) goto error;
  renderer->has_last_colors = true;
  renderer->last_background = colors.background;
  renderer->last_foreground = colors.foreground;

  *out_frame = frame;
  return (int32_t)GHOSTTY_SUCCESS;

error:
  return (int32_t)result;
}

/* Show what is on screen now even though a program is holding it, as when
 * the pane is resized or scrolled: the hold ends for this renderer, though
 * the program's mode is left alone. */
void mux_ghostty_renderer_release_hold(mux_ghostty_renderer_t raw_renderer) {
  mux_ghostty_renderer_impl_t *renderer = raw_renderer;
  if (renderer != NULL) {
    renderer->held = false;
  }
}

/* The images on screen as of the renderer's last frame, drawing order left
 * to the caller. The list is the renderer's and lasts until its next call. */
int32_t mux_ghostty_renderer_images(
    mux_ghostty_renderer_t raw_renderer,
    const mux_ghostty_image_placement_t **out_placements,
    size_t *out_len) {
  mux_ghostty_renderer_impl_t *renderer = raw_renderer;
  if (renderer == NULL || out_placements == NULL || out_len == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  *out_placements = NULL;
  *out_len = 0;
  GhosttyResult result = ghostty_render_state_get(
      renderer->state, GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR,
      &renderer->images);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;

  size_t len = 0;
  while (ghostty_render_state_image_iterator_next(renderer->images)) {
    GhosttyImageProtocol protocol = GHOSTTY_IMAGE_PROTOCOL_KITTY;
    result = ghostty_render_state_image_get(
        renderer->images, GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL, &protocol);
    /* Protocols added later are left out until Mux knows their pixels. */
    if (result != GHOSTTY_SUCCESS || protocol != GHOSTTY_IMAGE_PROTOCOL_KITTY) {
      continue;
    }
    if (!ensure_array_capacity(
            (void **)&renderer->placements,
            &renderer->placement_capacity,
            len + 1,
            sizeof(*renderer->placements))) {
      return (int32_t)GHOSTTY_OUT_OF_MEMORY;
    }
    mux_ghostty_image_placement_t *placement = &renderer->placements[len];
    memset(placement, 0, sizeof(*placement));
    GhosttyImageLayer layer = GHOSTTY_IMAGE_LAYER_ABOVE_TEXT;
    const GhosttyRenderStateImageData keys[] = {
        GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_Z,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH,
        GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT,
    };
    void *values[] = {
        &placement->image_id,
        &placement->image_generation,
        &layer,
        &placement->z,
        &placement->col,
        &placement->row,
        &placement->offset_x,
        &placement->offset_y,
        &placement->width,
        &placement->height,
        &placement->source_x,
        &placement->source_y,
        &placement->source_width,
        &placement->source_height,
    };
    result = ghostty_render_state_image_get_multi(
        renderer->images, sizeof(keys) / sizeof(keys[0]), keys, values, NULL);
    if (result != GHOSTTY_SUCCESS) {
      continue;
    }
    placement->layer = (uint8_t)layer;
    len++;
  }
  *out_placements = renderer->placements;
  *out_len = len;
  return (int32_t)GHOSTTY_SUCCESS;
}

typedef struct {
  uint64_t generation;
  const uint8_t *data;
  size_t len;
  uint32_t width;
  uint32_t height;
  uint8_t format;
} mux_ghostty_image_pixels_t;

/* An image's current pixels, borrowed from the terminal until it next
 * changes. GHOSTTY_NO_VALUE when there is no such image, or its pixels are
 * still arriving. */
int32_t mux_ghostty_terminal_image_pixels(
    mux_ghostty_terminal_t raw_terminal,
    uint32_t image_id,
    mux_ghostty_image_pixels_t *out_pixels) {
  GhosttyTerminal terminal = (GhosttyTerminal)raw_terminal;
  if (terminal == NULL || out_pixels == NULL) {
    return (int32_t)GHOSTTY_INVALID_VALUE;
  }
  memset(out_pixels, 0, sizeof(*out_pixels));
  GhosttyKittyGraphics graphics = NULL;
  GhosttyResult result = ghostty_terminal_get(
      terminal, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &graphics);
  if (result != GHOSTTY_SUCCESS) return (int32_t)result;
  GhosttyKittyGraphicsImage image =
      graphics == NULL ? NULL : ghostty_kitty_graphics_image(graphics, image_id);
  if (image == NULL) {
    return (int32_t)GHOSTTY_NO_VALUE;
  }
  GhosttyKittyImageFormat format = GHOSTTY_KITTY_IMAGE_FORMAT_RGBA;
  GhosttyString pixels = {0};
  const GhosttyKittyGraphicsImageData keys[] = {
      GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_GENERATION,
      GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH,
      GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT,
      GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT,
      GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS,
  };
  void *values[] = {
      &out_pixels->generation,
      &out_pixels->width,
      &out_pixels->height,
      &format,
      &pixels,
  };
  result = ghostty_kitty_graphics_image_get_multi(
      image, sizeof(keys) / sizeof(keys[0]), keys, values, NULL);
  if (result != GHOSTTY_SUCCESS) {
    memset(out_pixels, 0, sizeof(*out_pixels));
    return (int32_t)result;
  }
  out_pixels->data = pixels.ptr;
  out_pixels->len = pixels.len;
  out_pixels->format = (uint8_t)format;
  return (int32_t)GHOSTTY_SUCCESS;
}
