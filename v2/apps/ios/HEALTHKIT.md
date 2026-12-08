# HealthKit for Orkestr (plan, not enabled)

Owner decision: HealthKit is offered to **all users** of the iPhone app.
This file is the plan only. The skeleton has **no** HealthKit entitlement,
no `NSHealth*` usage strings and no HealthKit code, and its tests fail if any
appear before the owner gate is passed.

## Shape

- **Read only, opt-in per data type**, asked in the app after the owner
  turns it on in Orkestr's settings. Nothing is read in the background
  before that.
- Data goes **only to the owner's own Orkestr server** (the saved origin),
  over the existing authenticated session. There is no third-party service.
- The server stores it as the owner's data, under the same backup, export
  and delete rules as conversations. Deleting it in Orkestr deletes it on
  the server; revoking the permission on the iPhone stops new reads.
- A separate server lane ("Health ingest") defines the API and storage; this
  app only reads HealthKit and posts to it.

## Gates

1. Server API and storage reviewed (Health ingest lane, coordinator).
2. Data types chosen by the owner (for example steps, sleep, heart rate).
3. Entitlement `com.apple.developer.healthkit` and the usage text, added on
   the Mac with the signing team (owner).
4. Privacy policy and App Store privacy labels updated for health data.
5. Apple review of the health use.
