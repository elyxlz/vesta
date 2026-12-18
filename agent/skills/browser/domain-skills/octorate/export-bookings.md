# Octorate booking export to Excel (admin.octorate.com/octobook/)

Prenotazioni > Statistiche > Esportare le prenotazioni.

## Export per property, not from the master

With a master (group) account active, "Salvare come file Excel" always opens "Esportazione
pianificata" (schedule the export and email it to the account mailbox), even for a tiny range.
With a single property active the same click downloads the .xlsx at once. So switch property
(see channel-manager.md) and export each one, about 40 s apiece.

## Steps

1. `reservation/list.xhtml`: the list is an Angular app in a same-origin iframe. Filters reset on
   every property switch and page load.
2. Set filters with real clicks: Stato X clears it to "Tutti gli
   stati" (includes cancelled; single-select). Data: pick "Arrivo" in the overlay, then the "Dal"
   datepicker (read-only input, typing does nothing; use its "Oggi" button or the calendar).
3. Iframe button "Statistiche" > "Esportare le prenotazioni": the top page goes to
   `/octobook/user/reservation/export.xhtml`, carrying the list filters read-only.
4. Columns are a PrimeFaces PickList, `PrimeFaces.widgets.widget_exportResForm_exportColumns`. Set
   the order in one go: `w.cfg.effect=null; w.removeAll();` then for each value
   `w.unselectAll(); w.selectItem(<li data-item-value=v>); w.add();`. With no effect the transfer
   is synchronous and the hidden select is updated.
5. `Browser.setDownloadBehavior` (allow, downloadPath), then click "Salvare come file Excel" (id
   unstable, find by text). The file lands as `<timestamp>.xlsx` within seconds; no download events
   arrive, so poll the directory.

## Column values

Item value = exported header: STATUS, REFER, CREATETIME, SOURCE, CUSTOMER, EMAIL, PHONE, PAID,
NOTE (guest requests), NOTES (internal), CHECKIN, CHECKOUT, CANCDATE, ADULTS, CHILDREN, ROOM,
RATE_PLAN, ROOM_TOTAL, TOTAL_STAY, TOURISTTAX, PROPERTY_NAME.
There are two "Check-in" items: DOC_CHECKIN is the document check-in, ARRIVAL the arrival hour.

Output: one sheet `Sheet0`, header row, dates as `dd/mm/yyyy` strings, status CONFIRMED/CANCELLED.
openpyxl's "no default style" warning is harmless.
