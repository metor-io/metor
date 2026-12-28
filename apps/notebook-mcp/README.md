# metor-notebook-mcp

Lets an agent, such as Claude Code, take part in the notebooks of a metor-db server. To the people
in a notebook it is one more of them, with a caret and the name of its program: "Claude Code
(agent)". It edits at once and without asking, and can undo only what it did itself.

```sh
cargo build --release -p metor-notebook-mcp
claude mcp add metor-notebook -- "$PWD/target/release/metor-notebook-mcp" --connect 127.0.0.1:2240
```

It speaks MCP on stdin and stdout. It shows in a notebook from the first tool that uses it until the
session ends.

| Tool | Does |
|---|---|
| `list_notebooks`, `create_notebook` | There is none to rename or delete a notebook. |
| `read_notebook` | Cells with their ids, texts and how they last ran, the time range, and who is there. |
| `read_result` | A query's rows, or what a Python cell drew and printed. |
| `edit_cell` | Replaces text that the cell has exactly once, and runs the cell. |
| `add_cell`, `move_cells`, `delete_cells` | Cells are queries, Python, Markdown and graphs. |
| `run_cells` | Runs some or all, waits, and shows what they leave. |
| `list_tables` | What queries can select from. |
| `undo` | Takes back the agent's last change. |

Each tool also says once what others changed since the agent last looked. A plot comes as the range
of each of its lines, not as a picture.

Everyone who can reach the server can edit its notebooks, and so can an agent through this. What
people wrote in them reaches the agent as text, so use it on servers whose users you trust.
