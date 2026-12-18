# Octorate automatic guest messages (admin.octorate.com/octobook/)

## Where they live

- Impostazioni > Email Templates = `/octobook/user/reservation/mail/list.xhtml`, an Angular iframe
  (`/pms/settings/mail-templates/list?...&token=<T>&property=<property_code>`). "Dettagli" opens
  `/pms/mail-templates/detail/<id>`.
- The list shows the active property's templates plus the master account's, which apply to every
  property.
- Web Concierge (`/octobook/user/webconcierge/edit.xhtml`) only holds settings; the guest-facing
  Web Concierge message is itself a mail template.

## REST API (faster than the UI for reading)

The iframe URL carries `token=<T>`; `Authorization: Bearer <T>` works on
`https://api.octorate.com/connect/rest/...`, from the page or curl. Without it: 401 errIdentityNotValid.

- `v2/mailTemplate/<prop>?includeMaster=true&page=0&size=100` (list), `v2/mailTemplate/<prop>/<id>` (detail).
  Fields: `type` (CONFIRMATION, BEFORE_CHECKIN + `advanceDays`, DOCUMENT_CHECKIN_REQUESTED,
  AFTERLEAVE), `active`, `siteIds` (`[]` = all channels), `orderedProcessors` (MAIL, DIRECT =
  OctoChat, CHANNEL = OTA messaging), `roomIds`, `ratePlansIds`, `subject`/`body` per language.
- `v2/reservation/<prop>?page=0&size=50`: `booker.emailAvailable`, `channelId` (274 Airbnb, 142 Booking.com).
- `v1/reservation/<prop>/sentEmails?refer=<refer>&fields=subject,toName,sentTime,templateId,success,errorDescription`:
  what was sent for one booking.
- `v1/chat/<prop>/threads?page=0&size=15` and `v1/chat/<prop>/threads/<id>/messages`: OTA-messaging
  sends carry attribute `MAIL_TEMPLATE_ID`; failures carry `ERROR_MESSAGE`.
- `v1/connection/light?accommodation=<prop>`, `v1/connection/external/<prop>/<conn_id>` (mapped
  listing). `v1/connection/<id>` answers 500.

## How Airbnb guests receive them

There is no Airbnb-specific switch (not in templates, the Airbnb connection, or property
settings). Airbnb guests have no email (`emailAvailable: false`), so with processors MAIL, DIRECT,
CHANNEL the MAIL step fails ("There is not any mail!") and the message goes out through Airbnb
messaging in the reservation's chat thread. A CHANNEL send fails with Airbnb's
`"one of 'message' or 'media_url' is required"` when the template has no text for the guest's
language: fill every language a template may be sent in.
