# Downloading a file (PDF etc.) through the browser

When curl gets a captcha or challenge page for a file URL (PMC, for one, serves curl a reCAPTCHA page), fetch the file from inside the browser, where the site's cookies already pass:

```python
import base64

goto_url(url)
wait(5)  # let the site's cookies and challenge settle
b64 = js("""fetch(location.href, {credentials: 'include'}).then(r => r.arrayBuffer()).then(b => {
  let s = '', u = new Uint8Array(b);
  for (let i = 0; i < u.length; i += 32768) s += String.fromCharCode.apply(null, u.subarray(i, i + 32768));
  return btoa(s);
})""")  # js() awaits the promise
open("/tmp/file.pdf", "wb").write(base64.b64decode(b64))
print(len(b64))
```

Write the file from the program, as above. Never print the base64 and rebuild the file from `output.stdout`: stdout is cut at `STDOUT_CAP_BYTES` (256 KiB, in `cli/src/vesta_browser/protocol.py`), which is only 192 KiB of decoded file, and the cut file still starts with `%PDF`. The cut shows only as `output_truncated` in `warnings`. A `js()` return value has no such cap.

Verify before sending the file anywhere: `pdfinfo /tmp/file.pdf` reports the page count (it errors on a cut PDF); for other types compare the size to the `Content-Length`.
