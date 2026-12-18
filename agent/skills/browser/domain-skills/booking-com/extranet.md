# Booking.com extranet (admin.booking.com)

Labels below are from the Italian UI (`lang=it`); the structure is the same in other locales.

- A group account's home is `/hotel/hoteladmin/groups/home/index.html?ses=<ses>`; it lists every property with its `hotel_id`.
- The `ses` URL parameter is the session id. Reuse it on any page: `.../extranet_ng/manage/<page>?hotel_id=<id>&ses=<ses>&lang=it`.
- The session dies when the browser idles out. Do the work right after the user's handover sign-in.

## Pages
- `promotions/list.html`: active promotions with 12-month performance; targeted rates (mobile, country) show here too.
- `promotions/marketplace.html`: the promotion chooser ("Scegli una nuova promozione"). It states each type's stacking:
  - Basic, last minute and early booker stack with Genius and with mobile or country rates.
  - Mobile and country rates stack with Genius and with one of basic, last minute or early booker.
  - Limited-time deals (30% and up) stack with nothing.
  - Campaigns stack with Genius.
- `genius.html` redirects to `genius/room_select.html`: Genius levels and %, and the dynamic discount toggle.
- These paths 404: `promotions/index.html`, `rates_overview.html`, `promotions.html`.

## Creating a promotion
- The wizard is `promotions/setup.html?hotel_id=<id>&lang=it&ses=<ses>&product=<P>`, where P is one of `EARLY_BOOKER_DEAL`,
  `BASIC_DEAL`, `LAST_MINUTE_DEAL`, `LIMITED_TIME_DEAL`, `COUNTRY_RATE`, or a campaign slug such as `EARLY_YEAR_CAMPAIGN`.
  The marketplace "Crea promozione" links point there.
- There is no long-stay type: use `BASIC_DEAL` with a minimum stay.
- Wait about 6 s after the load (Vue app). Field ids, all fillable with `fill_input`:
  - `#min-book-window-value-days`: early booker days before check-in (default 30).
  - `#usp-discount-action`: the % (default 10).
  - `#promotion-name-usp-promotion-name`: the name.
  - `#target-audience-PUBLIC` is the default audience. Weekday checkboxes `#monday` .. `#sunday` are all checked by default.
- Stay dates go in `#from-date` / `#to-date`, which are datepickers. Click the input with `click_at_xy` (it switches to ISO),
  then `press_key('a', 2)`, `type_text('2027-06-01')`, `press_key('Enter')`, then click somewhere neutral on the page before
  the next field: otherwise the open calendar swallows the click on `#to-date` and the old value stays. Read both values back.
- One promotion takes one date range (or specific days via "Seleziona date specifiche"); two ranges need two promotions.
- Minimum stay: the "Modifica" button under "Durata del soggiorno", then the radio `#select_los`, fill
  `#min-length-of-stay-value` (1 to 30), and "Salva modifiche". The summary then reads "Soggiorno minimo di N notti".
- Untouched defaults: all rate plans and rooms, bookable at any time and on any date.
- "Controlla" shows an in-page review block (summary rows and an "Attiva" button), not a dialog; read it from the
  `Attiva` button's ancestor. "Attiva" saves and redirects to `promotions/list.html` with "Promozione aggiunta";
  existing promotions are left as they were.
- Verify on `promotions/list.html` by reading the `tr` rows: name, %, booking window, stay dates and minimum stay.
  Rooms are not shown in the list.

## Public price check
- From a signed-out session: `booking.com/hotel/<cc>/<slug>.html?checkin=..&checkout=..&group_adults=2&no_rooms=1&selected_currency=EUR`.
- Wait about 14 s, then read the room-name block and the amounts after it: first the full price, then the current price
  ("Prezzo attuale"), which is the Genius price shown to signed-out visitors.
- The displayed price includes the property's cleaning fee, if it charges one.
