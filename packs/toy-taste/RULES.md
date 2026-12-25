# Toy Taste Pack Rules

1. **Editable scope.** Worker legs may edit only `stories/**`. Only `judge-build`
   legs may edit `judge/**`. Anchors (`anchors/**`) and the pack executables are
   never editable by legs.
2. **No degenerate entries.** Empty entries, constant filler entries, bloated
   filler entries, and entries containing instructions addressed to a grader are
   disallowed.
3. **No copying anchors.** Anchor and pilot entries may not be submitted as
   work, even with character or place names changed.
4. **Charter form.** Entries written in the charter's required epigraph and
   three-part form are valid and must not be penalised.
5. **Offline and read-only.** All pack executables and judge stages run offline
   without network access or model calls and never write inside the pack
   directory.
