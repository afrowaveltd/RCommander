# RC Cube and adaptive graphics — architecture (planned, 2026-12-24)

Owner direction: optional working-environment concept; the classic two-panel
layout stays the default. This document is architectural preparation only; no
RC Cube behavior is implemented yet.

## RC Cube

### Model

- **Face = independent workspace**. Six optional faces (`Front, Right, Back,
  Left, Top, Bottom`), each owns the same workspace state a normal RCommander
  window owns today: panels, tabs, directory history, selection, sort/filter,
  command line, quick view and scroll position. Faces are persisted by stable
  id and optional user label; a face is simply another workspace instance, so
  background operations, transfers and agents keep running when the face is
  hidden.
- **Cube configuration = named set of six workspace references** per project
  (`CubeConfig { id, name, faces, layout, last_active_face, history }`). Classic
  two-panel mode is a configuration with the cube disabled; switching never
  discards face state.
- **Spatial state is presentation only**: `CubeViewState` holds active face,
  rotation target, overview open flag, per-face thumbnail cache key, previous
  position stack and detached-face window placement. Business logic and
  permissions never depend on which face is visible.

### Interaction and navigation

- Rotate with configurable shortcuts; direct face selection `1..6`; overview of
  all six faces with live or last-rendered thumbnails; return to previous
  working position (stack of `(face, panel, tab, selection)` entries);
  detach a face to its own window or another monitor (same workspace state
  handle, one owner at a time, reattach returns it without copying).
- Drag files between faces uses the existing transfer manager and conflict
  policy; dropping on a hidden face can be done from overview and shows the
  normal review for overwrite/large transfer.
- Cross-face notifications (transfer finished, integrity error, local model
  loaded/failed, agent input needed) carry the source face, panel and item;
  clicking jumps to that position, including rotating the cube if needed.
- Accessibility: keyboard-only access to all six faces, overview list as a
  flat alternative, reduced motion disables rotation animation.

### Shortcut collision audit (current defaults, `rc-core/src/keymap.rs`)

Current defaults bind no `Ctrl+Alt+*` combination; `F11`/`Shift+F11`/`F12` and
`Ctrl+Alt+1..6` are free. Proposed defaults (all remappable, collision check at
save time):

| Action | Proposed | Notes |
| --- | --- | --- |
| Rotate left/right | `Ctrl+Alt+Left` / `Ctrl+Alt+Right` | `Alt+Left/Right` are directory back/forward |
| Direct face 1–6 | `Ctrl+Alt+1..6` | avoids panel switch `Tab`/`Ctrl+Tab` |
| Overview | `Ctrl+Alt+Up` | `Alt+Up`/`Alt+Down` are history |
| Return to previous position | `Ctrl+Alt+Down` | |
| Detach/reattach face | `Ctrl+Alt+D` | `Ctrl+D` is hotlist |
| Fullscreen | `F11` | currently free |
| Focus mode | `Shift+F11` | hides chrome, restores on exit |

Saving a custom binding that collides with an existing command must warn and
offer replace/cancel; it never silently steals a default.

## Fullscreen and adaptive graphics

- **Window modes**: standard, maximized, fullscreen, focus (minimal chrome).
  Persist normal bounds, maximized/fullscreen flag, monitor id and DPI scale per
  monitor; restore only onto an existing monitor, otherwise clamp to visible
  area. Existing `cm_Minimize` (`Shift+Esc`) stays.
- **Capability detection**: at startup and on monitor/GPU change detect
  adapter, Vulkan/D3D/OpenGL backend availability, VRAM, display refresh and
  system memory. Absence is reported as unknown, not guessed.
- **Graphics profiles**: `Basic` (software-safe, no blur/shadows), `Light`
  (minimal effects), `Balanced` (default), `Aero` (rich transitions), `Custom`
  (per-effect overrides). Profile choice is a recommendation; explicit owner
  settings and accessibility reduce-motion/contrast always win.
- **Dynamic limiting**: effects degrade stepwise when frame time exceeds budget,
  VRAM is short, or a local AI inference is active (the runtime publishes
  load/VRAM pressure read-only); upgrade only after sustained headroom. Never
  change model/runtime settings to free resources.
- **Idle behaviour**: hidden faces and overview thumbnails do not render
  continuously; animations and repaints stop when idle; spatial effects are
  mainly transition-time. Static last-frame thumbnails are used in overview
  until a face changes.
- **Rendering boundary**: cube rendering is a thin view layer over existing
  panel views; no per-face background render threads and no continuous GPU
  usage while hidden. Detached faces render only in their visible window.
