# BFI IMAX: performance listing and seat map

`https://whatson.bfi.org.uk/imax/Online/` (AudienceView/Tessitura). The listing and seat-map sections
are read only. The booking section at the end selects seats and pays: run it only on the user's go.

## Engine and access

- Standard chromium, NOT `--stealth`. Plain HTTP gets a WAF 403; camoufox hangs on the Cloudflare
  challenge, chromium clears it in about 1 to 3s.
- During a ticket drop the whole site sits behind Queue-it: final URL host `*.queue-it.net`, title
  `Queue-it`. Treat that as a queue state, not as a page with zero results.

## Film page URL

```
https://whatson.bfi.org.uk/imax/Online/default.asp?BOparam::WScontent::loadArticle::permalink=<slug>&BOparam::WScontent::loadArticle::context_id=
```

The trailing `&BOparam::WScontent::loadArticle::context_id=` is REQUIRED; without it the permalink
redirects to the homepage. Example slugs: `dune-part-three-imax`, `preview-dune-part-three-imax`.
Content hydrates after load: poll the DOM for a second or two after `wait_for_load()`. A cold session's first hit
redirects to the homepage even with the suffix; navigate again and it lands (title
`Buy cinema tickets for <film> | BFI IMAX`). A wrong slug lands on `error.asp`.

## Listing (paginated, 15 per page)

- Bookable performance: `a[aria-label^="Buy, <film>, "]`, aria-label like
  `Buy, Dune: Part Three, Monday 04 January 2027 20:30`.
- Sold out: no anchor. In `document.body.innerText` the line `Weekday DD Month YYYY HH:MM` is
  followed by `BFI IMAX` then `Sold out!` (a bookable one by `Buy`).
- Pager: `ul.pagination a.page-link`, innerText `2`..`5` and `»` (current page is not a link).
  Scope the click to the pager: the page also has a calendar of `button.calendar-date-button` day
  numbers that collide with page numbers. JS click, then wait ~2.5s:

```python
js("[...document.querySelectorAll('ul.pagination a.page-link')].find(x=>x.innerText.trim()=='2').click()")
wait(2.5)
```

Confirm the page changed (first listed date differs) before reading it.

## Opening a seat map

Buy anchors have NO href. A coordinate click does not navigate; a JS `.click()` does:

```python
label = "Buy, Dune: Part Three, Monday 04 January 2027 20:30"
js("[...document.querySelectorAll('a[aria-label]')].find(x=>x.getAttribute('aria-label')===%s).click()" % json.dumps(label))
```

It lands on `/imax/Online/mapSelect.asp` (title "Get seats!"). `.performance-info` innerText
names the performance (film, `BFI IMAX`, then a dash and `Friday 01 January 2027 12:00`): check
it before trusting the map. To open another performance, navigate
back to the film page URL and paginate again.

## Seat map

About 496 `circle[data-seat-row]` elements (wait until more than 300 have rendered):

- `data-seat-row`: A..Q (no I, no O), front to back.
- `data-seat-seat`: seat number. Rows hold about 33 to 38 seats; centre = (n+1)/2.
- `data-status`: `A` available (drawn as a big dot), `S` sold, `U` unavailable/blocked,
  `O` other/held. Only `A` is free.

```python
circles = js(
    "JSON.stringify([...document.querySelectorAll('circle[data-seat-row]')].map(e=>[e.dataset.seatRow,e.dataset.seatSeat,e.dataset.status]))"
)
```

## Signing in

`login.asp` has `input[name=loginName]`, `input[name=loginPassword]`, submit `input[name=login]`. Setting the
values with `fill_input` leaves you on the sign-in page. What works: `el.focus()` on each field, `type_text`, then a
JS `.click()` on `input[name=login]`. A coordinate click on a field may not focus it, and Enter may not submit, so
check each field's `value.length` before submitting. Success shows "Sign out" in the header (it can sit in markup
that `innerText` misses, so check `innerHTML` too). Dismiss the cookie banner ("Continue without Accepting") first.

## Booking end to end (standard chromium)

- Seat select: `circle.dispatchEvent(new MouseEvent('click',{bubbles:true}))`; a coordinate click does not register. Each click opens a `#price_type_section` dialog that auto-assigns the adult price; call `closePriceTypeSection()`. Confirm via `.selected_seat_info` / `circle.checked_seat`.
- Do select + "Add to basket" + the no-refunds modal's "Continue" in ONE exec: on a busy drop, seats chosen across several slow calls get taken by others ("These seats are no longer available"). The basket gives a 10 min timer.
- Sign in when checkout redirects to `login.asp?targetPage=orderQuestions.asp`, as in Signing in above.
- Delivery: E-Ticket radio is preselected; `input[name=continue]`.
- Payment (`orderContact.asp`): pick the VISA radio, fill the plain text inputs ending `::account_number`, `::expiration_date` (MMYY), `::cardholder_name`, `::cvv_code` (focus + type_text). Click `#buyBtn` ONCE; a Terms modal then appears, `#popupDiv_okayButton` (Accept) submits. Success lands on `viewOrder.asp` "Order created", with an Order Number.
- Past bookings: `ticketUsage.asp` (signed in) lists every film, date, row and seat.
