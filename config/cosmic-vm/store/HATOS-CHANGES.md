# Changes from System76 COSMIC Store Epoch 1.0.15

- Rename the package, binary, localization domain and desktop ID for HATOS.
- Add a Hat Rack backend for signed offline catalogs, installed package
  state, updates, transactions, and launch registrations.
- Use the local catalog directly for the HATOS views and package actions.
  This avoids the background-task stalls observed in the native x86 VM.
- Run Hat Rack transactions in a blocking worker instead of the application
  update handler, so the Store keeps processing events while Rack extracts
  and syncs files.
- Keep the loaded catalog and installed list when update planning fails:
  log the error and publish an empty update list instead of discarding the
  snapshot.
- Read the Open action from the current installed package registrations.
- Allow the offline detail view to use the space available when there is
  no app icon.
- Build with Wayland and desktop integration. The HATOS build uses the
  offline Hat Rack backend and does not enable Flatpak or logind.
