The lanes of this project finished less work than they could have. Find out why, using only what you can read; you change nothing in the project.

The throughput report:

{{inputs.report}}

The exported ledger files (jobs and their steps by month, waits, refusal counts and daily samples of the machine), one path per line:

{{inputs.ledger_files}}

Read the files the report points at. For each lane that finished little, find the cause: idle gaps and their reasons (the picker had nothing, a pool, a usage limit, a halt, a stop), waits that ran long, jobs that failed or were retried, and steps that ran on a heavier model than they needed. Where the daily samples show load, memory, swap or free space at its limit during a slow stretch, say so.

Write your findings as a short document: what was slow, the evidence (job, wait or sample rows, by name and time), and what to change, most useful first. Do not change the routing table or any setting; name the change and leave it to a person. Report `findings` as the path of the document.
