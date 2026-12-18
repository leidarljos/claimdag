`claimdag list` takes `--status`, `--assignee`, `--kind` and `-n`.
Repeat `--status`, `--assignee` or `--kind` to match any value given.
A node is kept when it matches every flag that was given.
`-n` keeps that many nodes after the other filters, newest first.
The text, JSON and Cap'n Proto forms all honor the filters.
A filter does not reveal a node the view already hides.
