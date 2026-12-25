# Read endpoints are open on the home network in the first cut

In the first cut Hausteich has no application tokens. Search, get item and get original are readable by any device on the home network; only Rinnsal writes require source tokens. This keeps the first cut simple and matches the login-free admin UI. An owner login and application tokens are deferred; if the home network stops being trusted, this decision must be revisited.
