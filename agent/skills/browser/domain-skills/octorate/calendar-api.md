# Octorate: bulk price and min stay through the REST API

The API spec lives at `https://api.octorate.com/connect/rest/v1/integration/openapi.yaml`.

## Token
Log in, then open `/octobook/user/channelmanager/list.xhtml`. The iframe `src` carries `token=<T>`; send it as `Authorization: Bearer <T>`. The token lives only as long as the web session: `ApiLoginMissing` means log in again.

## Read
`GET /connect/rest/v1/calendar/{accommodation}?dateFrom=YYYY-MM-DD&dateTo=YYYY-MM-DD&page=0` returns `{data:[{id,name,days:[{date,price,availability,minStay,maxStay,stopSells,...}]}], page:{page,totalPages}}`.
- Pages are 0-based. Asking for `page=1` on a single page result returns nothing.
- Derived rate rooms (e.g. a "flexible" rate at a fixed markup) are listed alongside their parent.

## Write
`POST /connect/rest/v1/calendar/bulk` with a body of `[{room, dateFrom, dateTo, values:{price, minstay}}]`.
- Only the fields you send change. Availability and stop sells stay as they are.
- Derived rooms follow their parent: the markup is kept and the min stay is copied.
- The response is `{process:[ids], success:true}`. The new values read back within seconds.
- Quota: every 15 room-days cost one unit. Merge consecutive days with identical values into one range.
- Changing a channel's price correction does not resend past pushes. Re-post the same values to push every date again with the new correction.

## Procedure
1. Back up the range with GET.
2. Write.
3. Re-read every day and compare it against the intended grid.
4. Compare availability and stop sells with the backup to prove nothing else moved.
