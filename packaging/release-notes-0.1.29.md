A fix release for 0.1.28. Upgrade if you run 0.1.28, then restart the service and the app.

## Fixed

- **Strategist, adapter author and prior-work reader runs failed on start** with the own engine, the default since 0.1.28. The sandbox hid the run folder they work from, so the run died with "Can't chdir" and "cgroup limits unavailable". The run folder is now visible to them, read-only.
  - If you moved these roles to Claude Code's engine as a workaround (`hk engine <role> claude`), you can move them back with `hk engine <role> own`.
- **Agents were told "public notebooks are ideas only"** even when the competition allows them as a base. The goal block, the strategist's instructions and gap mode now follow the competition's public-code setting. The enforcement in code already did.
- **The data probe crashed on columns that hold arrays**, such as mass-spectrum peak lists, which left fields blank on the approval form. Such columns are now probed and listed as array columns.
