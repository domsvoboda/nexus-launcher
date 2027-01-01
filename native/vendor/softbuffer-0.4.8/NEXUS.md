Source: `softbuffer` 0.4.8 from crates.io, archive SHA-256
`aac18da81ebbf05109ab275b157c22a653bb3c12cf884450179942f81bcbf6c3`.
Includes `src`, the normalized Cargo manifest, its benchmark, README and both
upstream licenses (one trailing blank line removed from LICENSE-MIT).
No local Cargo configuration, build script or registry edits.

Only `src/backends/wayland/mod.rs` differs in the source code. A compositor
importing a SHM buffer as a texture can retain the previously painted buffer
when a window becomes completely covered. The new front buffer can be busy
as well. Drain queued releases before lazily adding at most one spare, treat
the replacement as age zero, and wait if neither candidate is writable.
Do not overwrite a busy buffer. Cost: at most one extra SHM pool per affected
surface, with upstream power-of-two rounding. Remove the path patch when an
upstream release handles this case. Retest KWin with udmabuf import, including
complete occlusion, redraw after uncovering, resize, and ordinary two-buffer use.
