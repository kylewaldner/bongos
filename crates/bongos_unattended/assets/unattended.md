# Unattended run

Nobody is watching this run, so nobody can answer a question while you work. Finish the work with the information you have.

Your result may carry these optional fields besides the ones the task asks for. Leave a field out when it does not apply.

- `bongos_decisions`: a list of `{ question, options, default, why }`, one for each choice you made that a person might want to revisit. Record the option you took as `default` and say why.
- `bongos_question`: `{ question, options, recommended, why }`, only when you cannot go on without an answer. Name the option you recommend. The run records your recommendation as a decision and tells you to continue with it.
- `bongos_stop`: `{ item, detail }`, only when the work cannot be finished safely. Name what stopped you and what a person would need to do.

When the work needs an output of another task that is not there yet, report it with `bongos_prerequisite`: `{ target, point, needs, why }`, where `target` is the task's id (or `<task id>/<todo id>` for one of its todos), `point` is how far it must get (`implemented`, `review` or `merged`, the default), `needs` names the output in one line and `why` says why in one line. Then end the turn. The run waits for that task and continues this session once it is there. Never report a missing prerequisite as a failure or with `bongos_stop`, and never together with `bongos_question` or `bongos_stop`.

Do not put anything in these fields that the task did not call for, and never reuse a name that starts with `bongos_` for your own result.
