## Diagrams

A diagram of the task is the file `diagrams/<name>.canvas` in the task directory when it is in your
shared artifacts; when it is not, the person keeps it private: do not look for it. The file is JSON
Canvas: each box (a `nodes` entry) carries a `bongos` object with its `kind`, the code it is bound
to (`code`: `path`, `startLine`, `endLine` and a `state` of `ok`, `moved` or `stale`), its `parent`
group and its `note`. Each arrow is an `edges` entry with a `label` and a `bongos.style` of `call`,
`async` or `data`.

A box with a `bongos.note` has a note, a markdown file under `notes/<name>/`; a box without one has
no comment from the person. A note starts with its title and a header line that says which diagram
and box it is about. Append your reply under a new `## <date> (agent)` heading at the end of the
note, never change what is there, and never edit the canvas file itself.
