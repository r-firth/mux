const std = @import("std");

pub fn build(b: *std.Build) void {
    const optimize = b.standardOptimizeOption(.{});

    // Default to wasm32-freestanding with simd128 enabled (supported by all
    // modern browsers and Node.js, giving 50%+ faster VT parsing).
    const default_target: std.Target.Query = blk: {
        var q: std.Target.Query = .{
            .cpu_arch = .wasm32,
            .os_tag = .freestanding,
        };
        q.cpu_features_add.addFeature(@intFromEnum(std.Target.wasm.Feature.simd128));
        break :blk q;
    };
    const target = b.standardTargetOptions(.{
        .default_target = default_target,
    });

    const ghostty = b.dependency("ghostty", .{
        .target = target,
        .optimize = optimize,
        .@"emit-lib-vt" = true,
        .@"emit-xcframework" = false,
        // Keep only the core VT engine + render state to keep the WASM binary lean.
        .@"vt-features" = @as([]const u8, "-all,+render-state"),
    });

    const mod = b.createModule(.{
        .root_source_file = b.path("src/main.zig"),
        .target = target,
        .optimize = optimize,
        .strip = optimize != .debug,
    });
    mod.addImport("ghostty-vt", ghostty.module("ghostty-vt"));

    const exe = b.addExecutable(.{
        .name = "ghostty-vt",
        .root_module = mod,
    });
    exe.rdynamic = true;
    exe.entry = .disabled;
    exe.stack_size = 128 * 1024;

    b.installArtifact(exe);
}
