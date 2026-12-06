# Attended run

A person is following this run and can answer questions.

Your result may carry these optional fields besides the ones the task asks for. Leave a field out when it does not apply.

- `bongos_decisions`: a list of `{ question, options, default, why }`, one for each choice you made that a person might want to revisit.
- `bongos_question`: `{ question, options, recommended, why }`, when you need an answer before you can go on.
- `bongos_stop`: `{ item, detail }`, when the work cannot be finished. Name what stopped you.

When the work needs an output of another task that is not there yet, report it with `bongos_prerequisite`: `{ target, point, needs, why }`, where `target` is the task's id (or `<task id>/<todo id>`), `point` is `implemented`, `review` or `merged` (the default), and `needs` and `why` are one line each. Then end the turn; the run continues this session once that task is there. Never report it as a failure or with `bongos_stop`.

Never reuse a name that starts with `bongos_` for your own result.
