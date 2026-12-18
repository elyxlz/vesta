# Octorate login (admin.octorate.com/octobook/)

Sign-in is username + password, then a magic-link email (page `magic-link-pending.xhtml`, "Check
your inbox"). The link must be opened on the same device, is single-use, and expires in about an hour.

## Completing the magic link in the agent's browser

1. The user signs in through a handover and ticks "Remember me" (an idle session loses its cookie
   after about 30 minutes otherwise).
2. Ask the user to copy the link from the email (long-press, copy) and paste it in chat WITHOUT
   opening it. Tapping the email button on a phone confirms the phone, not the agent's browser.
3. Open the pasted link with `new_tab(url)`. Never `goto_url` it in the pending tab: the pending tab
   is the one that completes the session, and navigating it away loses the login (the page still
   says "You have successfully logged in" but no session cookie survives).
4. The new tab shows "You have successfully logged in." with a **Login** button: click it. It lands
   on `/octobook/user/dashboard.xhtml`. Reloading the pending tab does nothing.

## Traps

- Never `goto_url` to probe login state while a pending tab exists; check `list_tabs()` first.
- Several sign-ins within a few minutes can stop the next email arriving (likely rate limited).
  Wait before retrying.
- Use a dedicated browser session for Octorate so other sites' sessions stay free, and do the work
  right after logging in.

## Session and page traps
- The session can drop within about 20 minutes even during active use, and it always drops when the browser idles out. Batch the work right after a login.
- A logged-out session keeps the requested URL (e.g. `reservation/list.xhtml`) and the title "Octorate" but renders the login form, so neither the URL, the title, nor a `list_tabs()` entry proves a session. Read the body: Username/Password fields mean logged out; a signed-in page has its iframe content loaded.
- Blue notice banners (security notices, product news) cover the top of every page and swallow clicks on filter bars and "..." menus. Close the banner first. Click coordinates taken from a clean page then land on the banner.
