# LinkedIn: send a connection request (no note)

Tested on the profile page (`/in/<slug>/`), English UI.

## Find the control

- The Connect control is an `<a>` (not a `<button>`) with `aria-label="Invite <Display Name> to connect"` and `href="https://www.linkedin.com/"`. Do not call `.click()` on it from JS, because that would follow the href. Click its center with `click_at_xy` instead. That opens the invite dialog.
- The page has a second, hidden copy (0x0 rect) and a "People you may know" sidebar with its own "Invite X to connect" links on the right (x around 965). To get the top card only, keep elements whose rect has width > 0 and x < 700.
- If the primary button is Follow, Connect is in the top card's `aria-label="More"` button. Click it, then click the `role=menuitem` `<a>` that has `aria-label="Invite ... to connect"`.
- Degree: the top of `main.innerText` contains `· 1st` / `· 2nd` / `· 3rd`. If it is 1st, you are already connected.
- Already pending: a top-card control has an aria-label that starts with `Pending, click to withdraw invitation sent to`.

## The dialog

- It is a native `<dialog>` element with no `role` attribute, so query `dialog` and keep the one with a visible rect.
- Its buttons are `Dismiss` (aria-label), `Add a note` (an `<a>`) and `Send without a note` (a `<button>`, matched by its innerText). Click the last one with `click_at_xy`.
- Some profiles ask for the member's email before you can connect. Look for an `input[type=email]` or the word "email" in the dialog, and press Dismiss if you find one.

## Confirm

- A toast with `Invitation sent to <First>.` appears (read it from `[role=alert]` / `[role=status]`), and the top card control changes to `Pending`.

## Search page notes

- People search: `/search/results/people/?keywords=<q>`. For each result card, take the `a[href*="/in/"]` and walk up to the parent with more than 4 lines of innerText. That gives you the name, degree, headline and location.
- The "unlimited search" Premium upsell banner contains the word "limit", so a plain regex for "limit" always matches. Match the real warning text instead.
