`claimdag list` takes `--status`, `--assignee`, `--kind` and `-n`.
Repeat a flag to match any of its values.
A node is kept when it matches every flag that was given.
`-n` keeps that many nodes after the other filters, newest first.
The text, JSON and Cap'n Proto forms all honor the filters.
A filter does not reveal a node the view already hides.
