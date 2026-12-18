# Octorate channel manager (admin.octorate.com/octobook/)

The admin is an old JSF/PrimeFaces app with newer Angular pages embedded in same-origin iframes.
Labels below are from the Italian UI.

## Property switcher

- A master (group) account sees a header dropdown listing every property as `a.ui-commandlink`
  (`href="#"`, ids like `j_idt508:N:j_idt510` that are NOT stable). Switch by text:
  `js("[...document.querySelectorAll('a.ui-commandlink')].find(a=>a.innerText.includes('<property_code>')).click()")`,
  then wait about 3 s.
- Read the active property: `document.body.innerText.match(/\d{6} [^\n]+/)`.
- Pages are per active property. With the master active, channel-manager pages show a dashboard,
  and opening another property's `edit.xhtml?id=` redirects to the list. Switch first, and switch
  back afterwards.

## Pages

- `/octobook/user/channelmanager/list.xhtml`: the list of connected sites lives in an iframe
  (`/admin/channel-manager/list?...&property=<property_code>`); read it via
  `document.querySelector('iframe').contentDocument`. Rows carry no id or href: to find a channel
  id, click the row's "Modifica" button inside the iframe and the top page navigates to
  `edit.xhtml?id=<channel_id>`.
- `edit.xhtml?id=<channel_id>`: connection settings, plain JSF form. Fields: `itemuser` / `itempass`
  (portal login), `maprules` (import filter, e.g. comma-separated Airbnb listing ids), `corrperc`
  (price correction), `hidAvail_input`, `hidComm_input` (commission), `travelAg_input` (billing profile).
- `mapping.xhtml?id=<channel_id>`: map Octorate room/rate to the portal room, plus the two
  "Confermo..." checkboxes.
- `add.xhtml`: portal list. Airbnb "Connetti" opens `edit.xhtml?portal=274`. For Airbnb the
  credentials must be the listing HOST's, not a co-host's; the first link shows an Airbnb consent
  screen, then a listing picker.
- `/octobook/user/calendar/index.xhtml`: availability and price rows per room, 31 days per view.

## edit.xhtml widgets

- **Price correction is a PrimeFaces Knob (canvas)**, not a text field. A click sets the value by
  angle and keys do nothing. Set it with `PrimeFaces.widgets.widget_corrperc.setValue(<n>)`, then
  check `#corrperc_hidden`.
- Commission `#hidComm_input` is a normal inputNumber: click, Ctrl+A, Backspace, type, Tab.
- Billing `#travelAg`: click the select, then the `#travelAg_items li` with the wanted text.
- Save is `#saveButton`. The "Salvato con successo!" growl vanishes in seconds: install a
  MutationObserver before clicking to catch it, then reload and re-read the fields.
- **"Esegui la sincronizzazione adesso" is an on/off switch, not a button** (id unstable). Set it
  ON, then Salva: rates and availability for the next 365 days are pushed. It resets after reload
  and does not push content.
- The "..." menu holds Importa prenotazioni, **Importa calendario** (pulls the portal calendar INTO
  Octorate, overwriting it; avoid), Attiva connessione (greyed out = already active), Contenuti Portale.
- A security-notice popup covers the top of screenshots; it does not block JS clicks.

## Reading a year of availability fast

The calendar has no JSON endpoint. The start date is `PF('calendarStart')`:
`setDate(new Date(y,m,d))`, then
`PF('calendarStart').cfg.behaviors.dateSelect.call(PF('calendarStart'),{})`, and wait for
`pfAjaxComplete`. Room-row cells are `td[data-day=N]` (N = offset from the start); class `av` =
open, `no` = closed (booked or blocked). Step 31 days at a time; 12 views take about 15 s.

## Tabs

After `new_tab()` / `close_tab()` the helper may point at a different tab than the one you are
working in. Re-`switch_tab(<id>)` to the working tab before acting.
