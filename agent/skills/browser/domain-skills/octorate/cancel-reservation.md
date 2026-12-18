# Octorate: cancel a reservation without emailing the guest

## Before acting
- Switch to the reservation's property first (header `a.ui-commandlink`, see channel-manager.md), and switch back to the master afterwards.
- Check the details read-only through the REST API (token from the list iframe `src`, see calendar-api.md):
  `GET v2/reservation/<property>?page=N&size=50` and filter on `refer` (the booking code). Useful fields: `status`, `checkin`/`checkout`,
  `roomName`, `product` (room id), `channelId`/`channelName` (270 "octoevo" is the Octorate booking engine, 274 Airbnb, 142 Booking.com),
  `totalPaid`, `deposit` (amount due, not paid), `booker.givenName`/`familyName`.
- A booking on a derived rate room (e.g. a "flexible" rate) carries the derived room's id in `product`, not the parent's; its PMS room is still the parent.
- Do not trust a booking-code-to-dates mapping handed to you; read it from the API.

## Open the detail
- Direct URL: `/octobook/user/reservation/modify.xhtml?refer=<CODE>&openReservationRoom=<reservation id>` (`id` from the API).
  Or, on `reservation/list.xhtml`, find the iframe `tr` that contains the code and click its "Dettagli" button.
- The detail is an Angular/PrimeNG app in a same-origin iframe (`/admin/reservations/detail/<CODE>?...`). Read it with
  `document.querySelector('iframe').contentDocument`. The first lines of `body.innerText` carry the status ("Confermata" / "Cancellata").

## Cancel
1. In the iframe, click the `span[role=button]` with text "Cancella prenotazione" (under the green status badge). It is a span, not a button.
2. A `[role=dialog]` opens ("Prenotazione <CODE>") with two PrimeNG toggles, both on by default:
   - `p-toggleswitch[formcontrolname=notifyCustomer]` ("Invia ospite") emails the guest. Turn it off by clicking its inner `input`.
   - `p-toggleswitch[formcontrolname=updateAvailability]` ("Aggiorna disponibilità") reopens the room. Leave it on.
   Check `input.checked` on both before confirming.
3. Click the dialog `button` "Cancella prenotazione" ("Annulla" closes without changes). The status turns to "Cancellata" within about 2 s,
   and the badge then offers "Conferma prenotazione" (re-confirm).

## Verify
- Reload the detail URL and read the status.
- `GET v1/reservation/<property>/sentEmails?refer=<CODE>&fields=subject,toName,sentTime,success`: no new entry after the cancel (with notify off).
- `GET v1/calendar/<property>?dateFrom=...&dateTo=...&page=0`: availability goes up by one on the freed nights, for the parent room and its derived rate rooms.
