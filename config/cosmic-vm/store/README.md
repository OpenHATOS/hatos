# HATOS COSMIC Store probe

This package adapts [System76 COSMIC Store Epoch 1.0.15](https://github.com/pop-os/cosmic-store/tree/epoch-1.0.15)
under GPL-3.0-only. The upstream revision and the HATOS patch are in this
directory. The original license is in [config/licenses](../../licenses/hatos-cosmic-store.txt).

The guest binary is `hatos-cosmic-store-probe` and its desktop ID is
`org.hatos.CosmicStore`. Hat Rack reads trust and data from the signed-in
user's XDG directories. Set up a trusted catalog before opening the Store.
The probe uses locally imported signed catalogs and uses the installed
Hat Rack CLI to apply package transactions and launch registered apps.
