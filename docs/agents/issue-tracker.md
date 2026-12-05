# Issue tracker: Plane

Issues and specs for this repo live as work items in Plane project **NCMD** "Naobi Command" (`ea16f5aa-b126-4492-a9d3-dfe4692f735b`) on https://projects.naobi.dev, workspace `naobi`. Use the Plane MCP tools (`mcp__plane__*`) for every operation. State and label IDs are in `~/.claude/plane-projects.md`.

## Conventions

- **Create**: `create_work_item(project_id, name, description_html, labels=[...], state=<Todo id>)`.
- **Read**: `retrieve_work_item_by_identifier("NCMD-12")`, plus `list_work_item_comments` for the discussion. A labelled item read in full fails with a label validation error: pass `fields` (`"name,description_html,state"`) to read it.
- **List**: `list_work_items(project_id, pql=...)`, filtered by label or state.
- **Sub-item**: set `parent=<parent work item id>` on create or update.
- **Comment**: `create_work_item_comment`.
- **Labels**: `manage_work_item_label` to add or remove.
- **Close**: comment with the outcome, then set state to Done (or Cancelled for `wontfix`).

## When a skill says "publish to the issue tracker"

Create a Plane work item in NCMD.

## When a skill says "fetch the relevant ticket"

Read it as in **Read** above.

## Blocking edges

Use a native relation: `create_work_item_relation(..., relation_type="blocked_by")`. A ticket is unblocked once every blocker is Done or Cancelled.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single work item with **child** work items as tickets.

- **Map**: one work item labelled `wayfinder:map` (create the label on first use), holding the Notes / Decisions-so-far / Fog body.
- **Child ticket**: a child via `parent=<map id>`, labelled `wayfinder:<research|prototype|grilling|task>`.
- **Blocking**: as in **Blocking edges** above.
- **Frontier query**: open children of the map with no open blocker and no assignee; first in map order wins.
- **Claim**: assign to Raihan (`68e1331e-9a15-4aa9-af3b-5f0dedc40d68`), the session's first write.
- **Resolve**: comment with the answer, set state to Done, then append a context pointer (gist + identifier) to the map's Decisions-so-far.

GitHub Issues on `mrraihan29/naobi-command` hold the earlier history (#1 to #29); new work goes to Plane.
