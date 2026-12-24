# Token Family — RC as backend for external visualization (planned, 2026-12-24)

Owner direction for the long-term Family House plan. The 3D/conference
application is an independent project; RCommander provides the interfaces and
authorization. No visualization code is added to RC.

## Interfaces RC should provide

- **Authorized MCP operations**: a dedicated tool surface for visualization
  clients (`viz.list_projects`, `viz.read_activity`, `viz.join_room`,
  `viz.post_board_item`, `viz.request_speak`, `viz.set_presence`) scoped by
  owner, household, project and privacy level. Every operation keeps the normal
  capability/grant checks and deny-wins policy; read-only scopes are distinct
  from write scopes.
- **Live event subscription**: an authorized, resumable stream of normalized
  events (agent started/paused/finished, task/step progress, message sent,
  shared file changed, project milestone, human presence, room opened/closed),
  with event ids, timestamps and redaction per audience. No raw prompts, keys or
  private paths leave their scope.
- **Representation model**: stable ids for agents, activities, conversations,
  shared projects and their relations, so external clients can render agents,
  their work and collaboration without reading internal chat storage directly.
- **Virtual conference rooms and shared boards**: rooms with membership,
  speaking queue, text/voice presence and shared board items tied to projects;
  rooms consume the same authorization as projects, and no room grants access
  to files by itself.
- **Human participation**: text first, voice later through the existing
  transcription/output path with explicit microphone consent; a person can
  always see who is present and leave.
- **Private vs public activities**: every event, room and board item carries an
  audience scope; private activities are not merely filtered in the UI — they
  are not emitted to unauthorized subscribers.
- **FamilyNet**: multiple households may exchange only explicitly published
  projects/rooms/events through the existing FamilyNet trust boundaries;
  per-household keys and revocation remain under owner control.
- **Agents proposing their own environment**: agents may submit layout/room/
  board proposals as typed requests; changing shared space requires owner or
  authorized-agent approval and is audited. Agents' leisure activity may have
  no economic output or predefined result — the plan explicitly leaves room for
  that creativity without turning it into a metric.

## Non-goals

- RC does not embed a 3D engine, avatar system or virtual world renderer.
- The independent visualization app is not granted implicit access to RC data;
  it connects only through the scoped interfaces above.
