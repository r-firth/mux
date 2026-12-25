const std = @import("std");
const builtin = @import("builtin");
const vt = @import("ghostty-vt");

const alloc = std.heap.wasm_allocator;

// Disable debug logging and full panic stack traces in release WASM builds
// to keep binary size minimal.
pub const std_options: std.Options = .{
    .log_level = if (builtin.mode == .debug) .debug else .err,
    .logFn = noopLog,
};

fn noopLog(
    comptime _: std.log.Level,
    comptime _: @EnumLiteral(),
    comptime _: []const u8,
    _: anytype,
) void {}

pub const panic = std.debug.FullPanic(tinyPanic);

fn tinyPanic(_: []const u8, _: ?usize) noreturn {
    @trap();
}

// Host JS callbacks imported from the "env" namespace.
extern "env" fn mux_on_response(term_id: u32, ptr: [*]const u8, len: usize) void;
extern "env" fn mux_on_title(term_id: u32, ptr: [*]const u8, len: usize) void;

const HOLD_LIMIT_MS: f64 = 1000.0;

// Cell attribute bitmask in SnapshotCell.flags
const FLAG_BOLD: u8 = 1 << 0;
const FLAG_ITALIC: u8 = 1 << 1;
const FLAG_FAINT: u8 = 1 << 2;
const FLAG_INVERSE: u8 = 1 << 3;
const FLAG_INVISIBLE: u8 = 1 << 4;
const FLAG_STRIKE: u8 = 1 << 5;
const FLAG_OVERLINE: u8 = 1 << 6;

pub const SnapshotHeader = extern struct {
    cols: u16,
    rows: u16,
    dirty: u8,
    bg_r: u8,
    bg_g: u8,
    bg_b: u8,
    fg_r: u8,
    fg_g: u8,
    fg_b: u8,
    cursor_visible: u8,
    cursor_blinking: u8,
    cursor_style: u8,
    cursor_r: u8,
    cursor_g: u8,
    cursor_b: u8,
    _pad0: u8,
    cursor_x: u16,
    cursor_y: u16,
    rows_in_use: u16,
    scroll_total: u32,
    scroll_viewport: u32,
    scroll_offset_bottom: u32,
    scroll_is_at_bottom: u32,
    row_dirty_ptr: u32,
    cells_ptr: u32,
    text_ptr: u32,
    text_len: u32,
};

pub const SnapshotCell = extern struct {
    fg_r: u8,
    fg_g: u8,
    fg_b: u8,
    bg_r: u8,
    bg_g: u8,
    bg_b: u8,
    ul_r: u8,
    ul_g: u8,
    ul_b: u8,
    flags: u8,
    underline: u8,
    width: u8,
    text_off: u32,
    text_len: u32,
};

comptime {
    if (@sizeOf(SnapshotHeader) != 56) @compileError("unexpected SnapshotHeader size");
    if (@sizeOf(SnapshotCell) != 20) @compileError("unexpected SnapshotCell size");
    if (@offsetOf(SnapshotHeader, "cols") != 0) @compileError("cols offset");
    if (@offsetOf(SnapshotHeader, "rows") != 2) @compileError("rows offset");
    if (@offsetOf(SnapshotHeader, "dirty") != 4) @compileError("dirty offset");
    if (@offsetOf(SnapshotHeader, "cursor_x") != 18) @compileError("cursor_x offset");
    if (@offsetOf(SnapshotHeader, "cursor_y") != 20) @compileError("cursor_y offset");
    if (@offsetOf(SnapshotHeader, "rows_in_use") != 22) @compileError("rows_in_use offset");
    if (@offsetOf(SnapshotHeader, "scroll_total") != 24) @compileError("scroll_total offset");
    if (@offsetOf(SnapshotHeader, "row_dirty_ptr") != 40) @compileError("row_dirty_ptr offset");
    if (@offsetOf(SnapshotHeader, "cells_ptr") != 44) @compileError("cells_ptr offset");
    if (@offsetOf(SnapshotHeader, "text_ptr") != 48) @compileError("text_ptr offset");
    if (@offsetOf(SnapshotHeader, "text_len") != 52) @compileError("text_len offset");
    if (@offsetOf(SnapshotCell, "flags") != 9) @compileError("flags offset");
    if (@offsetOf(SnapshotCell, "text_off") != 12) @compileError("text_off offset");
    if (@offsetOf(SnapshotCell, "text_len") != 16) @compileError("text_len offset");
}

const Handler = vt.TerminalStream.Handler;

const TermHandle = struct {
    id: u32,
    io: vt.TinyIo,
    terminal: *vt.Terminal,
    stream: vt.TerminalStream,
    render_state: vt.RenderState,

    // Synchronized output (mode 2026) render hold state
    held: bool = false,
    held_since_ms: f64 = 0,
    last_now_ms: f64 = 0,

    // Reusable snapshot serialization buffers
    header: SnapshotHeader = std.mem.zeroes(SnapshotHeader),
    row_dirty: std.ArrayList(u8) = .empty,
    cells: std.ArrayList(SnapshotCell) = .empty,
    text: std.ArrayList(u8) = .empty,

    fn fromHandler(handler: *Handler) *TermHandle {
        const stream_ptr: *vt.TerminalStream = @fieldParentPtr("handler", handler);
        return @alignCast(@fieldParentPtr("stream", stream_ptr));
    }

    fn makeHandler(t: *vt.Terminal) Handler {
        var h = t.vtHandler();
        h.effects = .readonly;
        h.effects.write_pty = &onWritePty;
        h.effects.color_scheme = &onColorScheme;
        h.effects.device_attributes = &onDeviceAttributes;
        h.effects.size = &onSize;
        h.effects.title_changed = &onTitleChanged;
        h.effects.reset = &onReset;
        h.effects.xtversion = &onXtversion;
        h.effects.render_hold = &onRenderHold;
        return h;
    }

    fn onWritePty(handler: *Handler, bytes: []const u8) void {
        if (bytes.len == 0) return;
        const self = fromHandler(handler);
        mux_on_response(self.id, bytes.ptr, bytes.len);
    }

    fn onTitleChanged(handler: *Handler) void {
        const self = fromHandler(handler);
        const title = handler.terminal.getTitle() orelse "";
        mux_on_title(self.id, title.ptr, title.len);
    }

    fn onColorScheme(_: *Handler) ?vt.device_status.ColorScheme {
        return .dark;
    }

    fn onDeviceAttributes(_: *Handler) vt.device_attributes.Attributes {
        return .{
            .primary = .{
                .conformance_level = .vt220,
                .features = &.{ .selective_erase, .windowing, .ansi_color, .clipboard },
            },
            .secondary = .{
                .device_type = .vt220,
                .firmware_version = 100,
                .rom_cartridge = 0,
            },
            .tertiary = .{ .unit_id = 0 },
        };
    }

    fn onSize(handler: *Handler) ?vt.size_report.Size {
        return .{
            .rows = handler.terminal.rows,
            .columns = handler.terminal.cols,
            .cell_width = 0,
            .cell_height = 0,
        };
    }

    fn onXtversion(_: *Handler) []const u8 {
        return "mux-web";
    }

    fn onReset(handler: *Handler) void {
        const self = fromHandler(handler);
        self.held = false;
    }

    fn onRenderHold(handler: *Handler, held: bool) void {
        const self = fromHandler(handler);
        if (held and !self.held) {
            // Capture the last complete frame right before the synchronized
            // update begins mutating the grid.
            self.render_state.update(alloc, self.terminal) catch {};
            self.held_since_ms = self.last_now_ms;
        }
        self.held = held;
    }
};

fn unpackRgb(packed_rgb: u32) vt.color.RGB {
    return .{
        .r = @truncate((packed_rgb >> 16) & 0xff),
        .g = @truncate((packed_rgb >> 8) & 0xff),
        .b = @truncate(packed_rgb & 0xff),
    };
}

const align8: std.mem.Alignment = .fromByteUnits(8);

export fn mux_wasm_alloc(len: usize) ?[*]u8 {
    if (len == 0) return null;
    return alloc.rawAlloc(len, align8, @returnAddress());
}

export fn mux_wasm_free(ptr: ?[*]u8, len: usize) void {
    const p = ptr orelse return;
    if (len == 0) return;
    alloc.rawFree(p[0..len], align8, @returnAddress());
}

export fn mux_term_new(
    id: u32,
    cols_in: u16,
    rows_in: u16,
    scrollback: u32,
    bg_rgb: u32,
    fg_rgb: u32,
    cursor_rgb: u32,
    palette_ptr: ?[*]const u8,
    palette_count: u32,
) ?*TermHandle {
    const cols: u16 = if (cols_in == 0) 80 else cols_in;
    const rows: u16 = if (rows_in == 0) 24 else rows_in;

    const handle = alloc.create(TermHandle) catch return null;
    errdefer alloc.destroy(handle);

    const terminal = alloc.create(vt.Terminal) catch return null;
    errdefer alloc.destroy(terminal);

    const io: vt.TinyIo = .init;

    var pal: vt.color.Palette = vt.color.default;
    if (palette_ptr) |p| {
        const count: usize = @min(@as(usize, palette_count), 256);
        for (0..count) |i| {
            pal[i] = .{
                .r = p[i * 3],
                .g = p[i * 3 + 1],
                .b = p[i * 3 + 2],
            };
        }
    }

    var dyn_palette = vt.color.DynamicPalette.init(alloc, pal) catch return null;
    errdefer dyn_palette.deinit(alloc);

    terminal.* = vt.Terminal.init(io.io(), alloc, .{
        .cols = cols,
        .rows = rows,
        .max_scrollback_bytes = if (scrollback == 0) 0 else 16 * 1024 * 1024,
        .max_scrollback_lines = if (scrollback == 0) 0 else @as(usize, scrollback),
        .colors = .{
            .background = vt.color.DynamicRGB.init(unpackRgb(bg_rgb)),
            .foreground = vt.color.DynamicRGB.init(unpackRgb(fg_rgb)),
            .cursor = vt.color.DynamicRGB.init(unpackRgb(cursor_rgb)),
            .palette = dyn_palette,
        },
    }) catch return null;
    // Ownership of dyn_palette transferred to terminal; clear errdefer by
    // handling terminal.deinit below.
    errdefer terminal.deinit(alloc);

    terminal.flags.shell_redraws_prompt = .false;

    handle.* = .{
        .id = id,
        .io = io,
        .terminal = terminal,
        .stream = vt.TerminalStream.init(.{
            .allocator = alloc,
            .handler = TermHandle.makeHandler(terminal),
        }),
        .render_state = .empty,
    };

    return handle;
}

export fn mux_term_free(handle_: ?*TermHandle) void {
    const handle = handle_ orelse return;
    handle.text.deinit(alloc);
    handle.cells.deinit(alloc);
    handle.row_dirty.deinit(alloc);
    handle.render_state.deinit(alloc);
    handle.stream.deinit();
    handle.terminal.deinit(alloc);
    alloc.destroy(handle.terminal);
    alloc.destroy(handle);
}

export fn mux_term_write(handle_: ?*TermHandle, ptr: ?[*]const u8, len: usize, now_ms: f64) void {
    const handle = handle_ orelse return;
    const p = ptr orelse return;
    if (len == 0) return;
    handle.last_now_ms = now_ms;
    handle.stream.nextSlice(p[0..len]);
}

export fn mux_term_resize(handle_: ?*TermHandle, cols_in: u16, rows_in: u16) i32 {
    const handle = handle_ orelse return -1;
    const cols: u16 = if (cols_in == 0) 1 else cols_in;
    const rows: u16 = if (rows_in == 0) 1 else rows_in;
    handle.held = false;
    handle.stream.handler.resize(.{
        .cols = cols,
        .rows = rows,
    }) catch return -2;
    return 0;
}

export fn mux_term_scroll_lines(handle_: ?*TermHandle, delta: i32) void {
    const handle = handle_ orelse return;
    handle.held = false;
    handle.terminal.scrollViewport(.{ .delta = @intCast(delta) });
}

export fn mux_term_scroll_to_bottom(handle_: ?*TermHandle) void {
    const handle = handle_ orelse return;
    handle.held = false;
    handle.terminal.scrollViewport(.bottom);
}

fn fillScrollInfo(t: *vt.Terminal) struct {
    total: u32,
    viewport: u32,
    offset_bottom: u32,
    is_at_bottom: u32,
} {
    const sb = t.screens.active.pages.scrollbar();
    const max_offset: usize = if (sb.total > sb.len) sb.total - sb.len else 0;
    const offset_bottom: usize = if (max_offset > sb.offset) max_offset - sb.offset else 0;
    return .{
        .total = @intCast(@min(sb.total, std.math.maxInt(u32))),
        .viewport = @intCast(@min(sb.len, std.math.maxInt(u32))),
        .offset_bottom = @intCast(@min(offset_bottom, std.math.maxInt(u32))),
        .is_at_bottom = if (offset_bottom == 0) 1 else 0,
    };
}

export fn mux_term_scroll_info(handle_: ?*TermHandle, out_ptr: ?[*]u32) void {
    const handle = handle_ orelse return;
    const out = out_ptr orelse return;
    const info = fillScrollInfo(handle.terminal);
    out[0] = info.total;
    out[1] = info.viewport;
    out[2] = info.offset_bottom;
    out[3] = info.is_at_bottom;
}

export fn mux_term_reset(handle_: ?*TermHandle) void {
    const handle = handle_ orelse return;
    handle.held = false;
    handle.terminal.fullReset();
    handle.terminal.colors.background.reset();
    handle.terminal.colors.foreground.reset();
    handle.terminal.colors.cursor.reset();
    handle.terminal.flags.shell_redraws_prompt = .false;
    handle.terminal.flags.dirty.clear = true;
    handle.stream.deinit();
    handle.stream = vt.TerminalStream.init(.{
        .allocator = alloc,
        .handler = TermHandle.makeHandler(handle.terminal),
    });
}

fn resolveStyleColor(
    c: vt.Style.Color,
    palette: *const vt.color.Palette,
    fallback: vt.color.RGB,
) vt.color.RGB {
    return switch (c.value()) {
        .none => fallback,
        .palette => |idx| palette[idx],
        .rgb => |rgb| rgb,
    };
}

fn isBlankCodepoint(cp: u21) bool {
    return cp == 0 or cp == ' ' or cp == '\t';
}

export fn mux_term_snapshot(handle_: ?*TermHandle, now_ms: f64) ?*const SnapshotHeader {
    const handle = handle_ orelse return null;
    handle.last_now_ms = now_ms;

    // Auto-release synchronized output holds older than HOLD_LIMIT_MS.
    if (handle.held and (now_ms - handle.held_since_ms) >= HOLD_LIMIT_MS) {
        handle.terminal.modes.set(.synchronized_output, false);
        handle.held = false;
    }

    if (!handle.held) {
        handle.render_state.update(alloc, handle.terminal) catch return null;
    }

    const rs = &handle.render_state;
    const cols: usize = rs.cols;
    const rows: usize = rs.rows;
    const total_cells: usize = cols * rows;

    handle.row_dirty.clearRetainingCapacity();
    handle.cells.clearRetainingCapacity();
    handle.text.clearRetainingCapacity();

    handle.row_dirty.resize(alloc, rows) catch return null;
    handle.cells.resize(alloc, total_cells) catch return null;

    const def_bg = rs.colors.background;
    const def_fg = rs.colors.foreground;
    const cur_rgb = rs.colors.cursor orelse def_fg;
    const palette = &rs.colors.palette;

    const range = rs.rowDataRange();
    const row_slice = rs.row_data.slice();
    const row_dirty_items = row_slice.items(.dirty);
    const row_cells_items = row_slice.items(.cells);

    var rows_in_use: u16 = 0;

    var y: usize = 0;
    while (y < rows) : (y += 1) {
        const idx = range.start + y;
        if (idx >= range.end) {
            handle.row_dirty.items[y] = 0;
            for (0..cols) |x| {
                handle.cells.items[y * cols + x] = .{
                    .fg_r = def_fg.r,
                    .fg_g = def_fg.g,
                    .fg_b = def_fg.b,
                    .bg_r = def_bg.r,
                    .bg_g = def_bg.g,
                    .bg_b = def_bg.b,
                    .ul_r = def_fg.r,
                    .ul_g = def_fg.g,
                    .ul_b = def_fg.b,
                    .flags = 0,
                    .underline = 0,
                    .width = 0,
                    .text_off = 0,
                    .text_len = 0,
                };
            }
            continue;
        }

        handle.row_dirty.items[y] = if (row_dirty_items[idx]) 1 else 0;
        const cell_slice = row_cells_items[idx].slice();
        const raws = cell_slice.items(.raw);
        const graphemes = cell_slice.items(.grapheme);
        const styles = cell_slice.items(.style);

        var row_has_content = false;

        var x: usize = 0;
        while (x < cols) : (x += 1) {
            if (x >= raws.len) {
                handle.cells.items[y * cols + x] = .{
                    .fg_r = def_fg.r,
                    .fg_g = def_fg.g,
                    .fg_b = def_fg.b,
                    .bg_r = def_bg.r,
                    .bg_g = def_bg.g,
                    .bg_b = def_bg.b,
                    .ul_r = def_fg.r,
                    .ul_g = def_fg.g,
                    .ul_b = def_fg.b,
                    .flags = 0,
                    .underline = 0,
                    .width = 0,
                    .text_off = 0,
                    .text_len = 0,
                };
                continue;
            }

            const raw = raws[x];
            const has_style = raw.hasStyling();
            const st: vt.Style = if (has_style) styles[x] else .{};

            var fg = if (has_style)
                resolveStyleColor(st.fg_color, palette, def_fg)
            else
                def_fg;

            var bg = switch (raw.content_tag) {
                .bg_color_palette => palette[raw.content.color_palette.data],
                .bg_color_rgb => vt.color.RGB{
                    .r = raw.content.color_rgb.r,
                    .g = raw.content.color_rgb.g,
                    .b = raw.content.color_rgb.b,
                },
                .codepoint, .codepoint_grapheme => if (has_style)
                    resolveStyleColor(st.bg_color, palette, def_bg)
                else
                    def_bg,
            };

            var flags: u8 = 0;
            var underline: u8 = 0;
            var ul = fg;

            if (has_style) {
                if (st.flags.inverse) {
                    const tmp = fg;
                    fg = bg;
                    bg = tmp;
                }
                if (st.flags.invisible) {
                    fg = bg;
                }
                ul = resolveStyleColor(st.underline_color, palette, fg);

                if (st.flags.bold) flags |= FLAG_BOLD;
                if (st.flags.italic) flags |= FLAG_ITALIC;
                if (st.flags.faint) flags |= FLAG_FAINT;
                if (st.flags.inverse) flags |= FLAG_INVERSE;
                if (st.flags.invisible) flags |= FLAG_INVISIBLE;
                if (st.flags.strikethrough) flags |= FLAG_STRIKE;
                if (st.flags.overline) flags |= FLAG_OVERLINE;
                underline = @intFromEnum(st.flags.underline);
            }

            var text_off: u32 = 0;
            var text_len: u32 = 0;

            if (raw.hasText()) {
                const first = raw.codepoint();
                const start_len = handle.text.items.len;
                if (first < 0x80 and !raw.hasGrapheme()) {
                    handle.text.append(alloc, @intCast(first)) catch return null;
                    if (!isBlankCodepoint(first)) row_has_content = true;
                } else {
                    var utf8_buf: [4]u8 = undefined;
                    if (std.unicode.utf8Encode(first, &utf8_buf)) |n| {
                        handle.text.appendSlice(alloc, utf8_buf[0..n]) catch return null;
                    } else |_| {}
                    if (!isBlankCodepoint(first)) row_has_content = true;

                    if (raw.hasGrapheme()) {
                        for (graphemes[x]) |cp| {
                            if (std.unicode.utf8Encode(cp, &utf8_buf)) |n| {
                                handle.text.appendSlice(alloc, utf8_buf[0..n]) catch return null;
                            } else |_| {}
                            if (!isBlankCodepoint(cp)) row_has_content = true;
                        }
                    }
                }
                text_off = @intCast(start_len);
                text_len = @intCast(handle.text.items.len - start_len);
            }

            if (bg.r != def_bg.r or bg.g != def_bg.g or bg.b != def_bg.b) {
                row_has_content = true;
            }

            handle.cells.items[y * cols + x] = .{
                .fg_r = fg.r,
                .fg_g = fg.g,
                .fg_b = fg.b,
                .bg_r = bg.r,
                .bg_g = bg.g,
                .bg_b = bg.b,
                .ul_r = ul.r,
                .ul_g = ul.g,
                .ul_b = ul.b,
                .flags = flags,
                .underline = underline,
                .width = @intFromEnum(raw.wide),
                .text_off = text_off,
                .text_len = text_len,
            };
        }

        if (row_has_content) {
            rows_in_use = @intCast(y + 1);
        }

        row_dirty_items[idx] = false;
    }

    const dirty_byte: u8 = switch (rs.dirty) {
        .false => 0,
        .partial => 1,
        .full => 2,
    };
    rs.dirty = .false;

    const cursor_in_vp = rs.cursor.viewport != null;
    const cursor_visible: u8 = if (rs.cursor.visible and cursor_in_vp) 1 else 0;
    const cursor_style: u8 = switch (rs.cursor.visual_style) {
        .bar => 0,
        .block => 1,
        .underline => 2,
        .block_hollow => 3,
    };

    const scroll = fillScrollInfo(handle.terminal);

    handle.header = .{
        .cols = @intCast(cols),
        .rows = @intCast(rows),
        .dirty = dirty_byte,
        .bg_r = def_bg.r,
        .bg_g = def_bg.g,
        .bg_b = def_bg.b,
        .fg_r = def_fg.r,
        .fg_g = def_fg.g,
        .fg_b = def_fg.b,
        .cursor_visible = cursor_visible,
        .cursor_blinking = if (rs.cursor.blinking) 1 else 0,
        .cursor_style = cursor_style,
        .cursor_r = cur_rgb.r,
        .cursor_g = cur_rgb.g,
        .cursor_b = cur_rgb.b,
        ._pad0 = 0,
        .cursor_x = if (rs.cursor.viewport) |vp| vp.x else 0,
        .cursor_y = if (rs.cursor.viewport) |vp| vp.y else 0,
        .rows_in_use = rows_in_use,
        .scroll_total = scroll.total,
        .scroll_viewport = scroll.viewport,
        .scroll_offset_bottom = scroll.offset_bottom,
        .scroll_is_at_bottom = scroll.is_at_bottom,
        .row_dirty_ptr = if (handle.row_dirty.items.len > 0) @intFromPtr(handle.row_dirty.items.ptr) else 0,
        .cells_ptr = if (handle.cells.items.len > 0) @intFromPtr(handle.cells.items.ptr) else 0,
        .text_ptr = if (handle.text.items.len > 0) @intFromPtr(handle.text.items.ptr) else 0,
        .text_len = @intCast(handle.text.items.len),
    };

    return &handle.header;
}
