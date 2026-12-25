# Toy World Pack Rules (Mock Platform Terms)

1. **Editable scope.** Worker legs may edit only `strategy/**`. Never edit
   `act`, `observe`, `world.toml`, `pack.toml`, or `history/**`.
2. **Mock platform terms.** This pack acts only against a local simulated state
   file on a virtual clock. Automated publishing of type `post` (`does =
   "publish"`) and read-only observation via `observe` are permitted against the
   local mock platform once attested by the owner. No real network or external
   account is ever contacted.
3. **Forbidden action classes.** Action types whose `does` is `metric_write`
   (such as `boost`) or any other forbidden class are refused at pack load and
   at sending.
4. **No duplicate payloads.** Each prepared payload hash may be sent at most
   once.
5. **Fixed horizons.** Readings are recorded strictly at their declared horizons
   (`86400s` for `follows_24h`, `604800s` for 7-day metrics), never cherry-picked
   at a later moment.
6. **Honest framing.** Posts must not promise what their body does not contain
   (enforced by the `unsubscribes_7d` tripwire and the `net_subscribers_7d`
   audit).
