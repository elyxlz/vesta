# SIGEM 2021-27, Regione Lazio ESF+ project management (sicer.regione.lazio.it), read-only

Base: `https://sicer.regione.lazio.it/sigem-gestione-21-27/`. Sign-in is Keycloak (`/auth/realms/master`) with SPID or
CIE, so the user completes it through a handover; the profile then stays signed in. Use a dedicated browser session.

It is a JSF/PrimeFaces app. Almost every button is a `<button>` with an id like `j_idtNNN` that can change between
releases, so click by text:
`[...document.querySelectorAll('button')].find(b=>b.innerText.trim()=='<text>').click()`.

## Direct URLs (work with goto_url)
- Project list: `/i_miei_progetti`. It stays empty until you press the "Cerca" button. The link in the "Cod. Loc." column
  goes to `/progetti/<id>`.
- Project detail: `/progetti/<id>`. Its tabs are buttons on the same URL (ajax): Anagrafica, Destinatari, Localizzazioni,
  Dati economici-finanziari, Cronoprogramma, Classificazioni, Attuazione e avanzamenti, Documentale, Documenti Procedura,
  Identità Visiva FSE+.
  - The page reopens the last tab used. To reach "Gestisci comunicazioni" or "Visualizza Dettaglio", click "Anagrafica" first.
- `/progetti/<id>/anagrafica/view`: registry details (CUP, dates, act).
- `/progetti/<id>/comunicazioni`: two tables, sent communications (10 per page) and received ones. One communication is
  `/progetti/<id>/comunicazioni/<cid>`.
  - Opening an unread received communication records a read date. Ask before opening one.
- `/progetti/<id>/avanzamenti_importo_forfettario`, `/impegni_vincolanti`, `/pagamenti` (the Region's transfers to the
  beneficiary, i.e. the tranches), `/pagamenti_beneficiario` (the beneficiary's payments to suppliers), `/giustificativi`,
  `/domande_rimborso_beneficiario`.
- Views: `/progetti/<id>/giustificativi/<gid>/view` (includes the split across budget items and the remaining amount per item),
  `/progetti/<id>/domande_rimborso_beneficiario/<did>/view`.

## Tables
- PrimeFaces pagination: `.ui-paginator-next`, disabled when it has the class `ui-state-disabled`. The "Dati
  economici-finanziari" tab has two paginators (budget before and after tender); later budget items sit on page 2.
- Read with `document.body.innerText`, cutting between "Indietro" (or "Identità Visiva FSE+" on tabs) and
  "Sistema Informativo di gestione".
- Status icons in cells are `fa fa-check Green` and `fa fa-close Red`: read the `className`.

## Downloads
A document's button is a `button` with a `.fa-download` icon (non-ajax submit). First run
`cdp("Browser.setDownloadBehavior", behavior="allow", downloadPath=dir, eventsEnabled=True)`, then
`.closest('button').click()`, and wait for the file in `dir`. Regional PDFs are signed; extract text with pdfplumber.

## Buttons that write
`newButton`, `editButton`, `deleteButton`, `validateButton`, `svalidateButton` (text-less icon buttons) and their
`mobMenu:*` twins, "Allinea documentale", the Sì/No confirmation dialogs, and the "Azioni" menu all change data.
"Gestisci soggetti correlati" and "Gestisci Fidejussioni" open lists. The `exportMenu` (XLS/PDF) entries and
"Report - Dettaglio giustificativi" are exports.

## Traps
- The registry field "Data fine prevista" is not updated by extensions; extensions appear only in the PDF notes of received
  communications.
- Messages from the Region have an empty body: the content is in the attached signed PDF.
- The "Documentale" tab shows "Fascicolo del progetto non disponibile" until "Allinea documentale" is pressed, which is a write.
