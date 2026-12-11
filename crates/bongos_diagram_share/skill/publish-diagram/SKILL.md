---
name: publish-diagram
description: Publish, update or delete a shareable diagram page for the user, as described by a request JSON file, and report the outcome in a result JSON file.
version: 1
---

# Publish a diagram

The message names a request file. Read it. It is JSON with the fields `schema`, `nonce`, `mode`, `html` and `result`.

## Modes

- `{"kind":"create"}`: publish the HTML file at `html` as a shareable page, using the user's Claude account tooling.
- `{"kind":"update","url":"..."}`: update the page at that url in place. The url must stay the same.
- `{"kind":"delete","url":"..."}`: delete the page at that url.

## Result

Write only the file at `result`. Write it to a temporary file next to it, then rename it over `result`, so it is never half written. Write no other file.

On success:

```json
{"schema":1,"skill_version":1,"nonce":"<copied from the request>","status":"ok","action":"created","url":"https://..."}
```

`action` is `created`, `updated` or `deleted` to match the mode. For `updated` and `deleted`, `url` is the request's url.
`url` must be the full canonical https url exactly as published, with a path (for example `https://claude.ai/...`), no spaces, no default port, lowercase host; anything else is rejected.

On any failure:

```json
{"schema":1,"skill_version":1,"nonce":"<copied from the request>","status":"error","reason":"<short reason>"}
```

## Rules

- Never print the url as the answer; the result file is the only answer.
- Never guess a url. Use only the url the publishing tool returned.
- Always copy `nonce` exactly from the request.
