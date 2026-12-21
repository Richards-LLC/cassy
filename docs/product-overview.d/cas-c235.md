## Core Concepts

Factory previews show both ends of long text and smaller screenshots when possible.
Claude Bash saves the full output in temporary storage. For a proxy result or
error, pass its handle back to `mcp_execute` in the same session to retrieve
the original. The server checks the registered caller and task scope.
