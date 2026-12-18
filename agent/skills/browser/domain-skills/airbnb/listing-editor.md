# Airbnb host listing editor and multicalendar (airbnb.<tld>)

Editor base: `https://www.airbnb.<tld>/hosting/listings/editor/<listing_id>/`. Labels below are
from the Italian UI; the structure is the same in other locales.

## Description sections (`details/description`)

- Sections are buttons whose first innerText line is the section name (summary, space, guest
  access, interaction, other notes). Click near the button's right edge to open the editor.
- Textareas are `textarea[name=<lang>]` (e.g. `it`, `en`); a language appears only once it is a
  listing language.
- Fill: click the textarea and `.focus()`, `press_key("a", modifiers=2)`, `press_key("Delete")`,
  `type_text(text)`, check `.value === text`, then click the LAST button with text "Salva". On
  save the textareas disappear and the editor closes.
- Verify by reloading, reopening the section, and comparing each textarea.

## Add a listing language

`preferences/languages/add`: click `#<lang>-checkbox-row-checkbox` (e.g. `#en-checkbox-row-checkbox`),
check it is the only checked box, click the last "Salva". `preferences/languages` then lists it.
This also creates an empty per-language title on `details/title`; leave it empty unless wanted.

## Beds (`details/sleeping-arrangements`)

Room cards are buttons (first innerText line is the room name). A card opens steppers
`button[aria-label=aggiungi]` / `sottrai`; the bed type is the first line of the 4th ancestor's
innerText. Click the stepper, then "Fatto" to save.

## Amenities (`details/amenities`)

The overview is text only. Go to `details/amenities/add` and click the button with aria-label
`Aggiungi <name>`. It SAVES IMMEDIATELY: the label turns into `Elimina questo servizio: <name>`.
Never click `Elimina ...` buttons by pattern. Match the exact amenity name (a balcony is
"Patio o balcone", there is no plain "Balcone").

## Traps

The sidebar repeats every editor link (title, price, calendar, photos); select targets inside the
section being edited, never by text across the whole page.

## Multicalendar data (read-only)

- `multicalendar/<listing_id>` loads via GraphQL `getDLSHostCalendar` (persisted query; take the
  URL from `performance.getEntriesByType('resource')`). Re-fetch from the page with
  `credentials:'include'`, header `x-airbnb-api-key` (from the page HTML `"key":"..."`),
  `variables.listingId = btoa('StayListing:<listing_id>')`, and any `startDate`/`endDate`; a
  12-month range works in one call.
- Days are `HostCalendarDayHostView` objects with `day`, `available`, `reservationData`,
  `hasPrivateNotes` (true on days a channel manager pushed), `priceData`. The response is about
  260 KB and gets truncated in stdout, so reduce it in the page before returning.
- Clicking a day only selects it; Escape deselects.
- `multicalendar/<listing_id>/availability-settings` (text is in `body`, not `main`) is read-only
  on channel-managed listings. Dates beyond the channel manager's push window stay closed.
- Displayed prices can differ from the channel manager's by Airbnb-side promotions (e.g. a
  new-listing discount), not only by the channel's price correction.

## Discounts on listings connected to a channel manager
- Read discounts at `/multicalendar/<id>/discounts`: weekly, monthly, last minute and early bird.
- Read cancellation at `/multicalendar/<id>/cancellation`: the policy plus the non-refundable option %.
- When a channel manager owns pricing, the editor opens, but typing does not register, Salva stays disabled, and a modal points to the "software di gestione". Change them in the channel manager, or have the host try from their own account.
- Octorate (per its community documentation): Booking Engine EVO > Sconti, create the discount, switch "Invia a Airbnb" on, Salva.
  - Early booking lead time ("Giorni di Anticipo") must be 28, 30, or a multiple of those (3 months is 90); last minute is 28 days or fewer.
  - One condition per discount; last minute and long stay cannot be combined. All Airbnb discounts share the same dates and rooms; when two overlap, Airbnb keeps the last saved.
  - Weekly and monthly discounts live in Octorate's Airbnb listing edit section, and a Booking Engine EVO discount sent to Airbnb can overwrite them.
