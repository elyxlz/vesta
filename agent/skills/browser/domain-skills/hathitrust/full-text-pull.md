---
hosts: hathitrust.org
---

# HathiTrust: pulling the full OCR text of a public domain volume

Field-tested 2026-12-31 on catalog.hathitrust.org and babel.hathitrust.org with a chromium
standard session. No sign-in is needed for Full view items; the browser session is needed
for its cookies, because Cloudflare fronts both hosts.

## Access basics

- `curl` and `http_get` get 403 or the Cloudflare challenge page ("Just a moment..."):
  drive a browser session instead. The challenge auto-clears there, and the cookies
  persist in the session profile.
- Catalog search is the VuFind style form:
  `https://catalog.hathitrust.org/Search/Home?lookfor=<terms>&type=all`.
- A record page is `https://catalog.hathitrust.org/Record/<recordnumber>`; its Full view
  links point at `https://babel.hathitrust.org/cgi/pt?id=<volume id>`.
- The unauthenticated text-only view, `cgi/ssd?id=<volume id>&seq=<n>`, serves one page at
  a time ("You have one page at a time access to this item"). There is no anonymous
  whole-book text there, and no Download accordion: that lives only on the `cgi/pt`
  book-viewer page, which `https://hdl.handle.net/<volume id>` redirects to.

## Getting the whole volume as text

The viewer's Download accordion offers Text (.txt) with Range "Whole item". None of the
obvious constructed requests produce the file:

- `http_get` runs outside the page session and answers 403.
- GET on `cgi/pt?id=<volume id>&format=plaintext&range=volume` returns the viewer HTML,
  not the file.
- Headless download-to-file stays empty even with `Page.setDownloadBehavior` or
  `Browser.setDownloadBehavior` set to allow plus an absolute `downloadPath`.

The working path, all inside one `browser exec`:

1. Expand the Download accordion with a coordinate click on its header; the form
   elements only exist in the DOM once it is open.
2. Click the "Text (.txt)" radio and the accordion's Download button. The site builds
   the file and opens a modal. Any modal opening collapses the accordion and shifts the
   sidebar: if a click opens the help/contact modal instead, close it, re-expand the
   accordion, re-check both radios, and locate the panel's Download button fresh (a
   screenshot is the cheap check; coordinates from an earlier dump can hit another
   trigger at the same point).
3. Read the modal's Download anchor: its href is the real endpoint,
   `https://babel.hathitrust.org/cgi/imgsrv/download/plaintext?id=<volume id>;bundle_format=text;marker=<token>;attachment=1`,
   where the marker token is issued by the server and cannot be constructed.
4. Fetch that URL from page context, which carries the session cookies, and pull the
   body through the CDP bridge in slices (the body is megabytes; js() awaits promises,
   so stash the text on `window` and read it back from Python):

```python
import json

info = js(
    "fetch('<modal href>').then(function(r){"
    "return r.text().then(function(t){window.__vol=t;"
    "return JSON.stringify({status:r.status, len:t.length, head:t.slice(0,150)})})})"
)
total = json.loads(info)["len"]
parts = []
for i in range(0, total, 200000):
    parts.append(js("window.__vol.slice(%d, %d)" % (i, i + 200000)))
text = "".join(parts)
```

Positive control: the text starts with `Title:` / `Publisher:` lines and the item's
handle (`hdl.handle.net/<volume id>`). A multi-million character volume should also
return nonzero counts for common words; zero everywhere means the pull failed, not that
the word is absent.

`js()` returns string values raw, without JSON encoding: validate each slice against
the exact expected length instead of JSON-parsing it, and retry the slice on a wrong or
empty return.

## Notes that save time

- The search-in-text form on the viewer is a JS (Svelte) app: `fill_input` sets the DOM
  value but the framework does not register it, so the box reads empty on submit. Click
  into the input and `type_text` instead, then submit. Ticking "Open results in a new
  tab" before submitting opens the search as its own URL
  (`cgi/pt/search?id=<volume id>&q1=<term>&...`).
- Accordion sections are collapsed by default: enumerate buttons and use
  `getBoundingClientRect` for visible coordinates instead of guessing positions, and
  re-open a section after any `goto_url`, because the SPA resets the sidebar.
