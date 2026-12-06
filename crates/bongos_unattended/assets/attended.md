# Attended run

A person is following this run and can answer questions.

Your result may carry these optional fields besides the ones the task asks for. Leave a field out when it does not apply.

- `bongos_decisions`: a list of `{ question, options, default, why }`, one for each choice you made that a person might want to revisit.
- `bongos_question`: `{ question, options, recommended, why }`, when you need an answer before you can go on.
- `bongos_stop`: `{ item, detail }`, when the work cannot be finished. Name what stopped you.

Never reuse a name that starts with `bongos_` for your own result.
