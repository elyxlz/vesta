# Expedia Partner Central: sign-in

- Property home: `https://apps.expediapartnercentral.com/supply/home?htid=<hotel id>`.
- Signed out, it redirects to `www.expediapartnercentral.com/Account/Logon?returnUrl=...` showing an "Email / Next" form (no password field on the first step, so check the body text, not only `input[type=password]`).
- Observed Dec 2026: a session created by a user handover expired within about 80 minutes while idle. Plan Expedia reads right after the user signs in, not hours later.
