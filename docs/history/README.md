# Design history

These documents describe designs that were replaced, or proposals from before the
feature was built. They are kept for the reasoning. Don't use them as a guide to
how Pack works today. They say "package" for what is now called a pack, and
`packages/` for the folder that is now `packs/`.

| Document | What became of it |
|---|---|
| [package-linking-exploration.md](package-linking-exploration.md) | Runtime composition with one instance per pack (`CompositionBuilder`). Removed in 0.9.0. |
| [pic-composition.md](pic-composition.md) | Packs sharing one memory through a PIC loader. Shipped in 0.8, removed in 0.10.0. |
| [package-linking.md](package-linking.md) | `packr link`, which fused packs into one shared-memory module. Removed in 0.11.0. |
| [MEMORY_ALLOCATION_RFC.md](MEMORY_ALLOCATION_RFC.md) | How the host returns data to a guest. Settled on allocating through the guest's exported `__pack_alloc`. |
| [EMBEDDED-TYPE-METADATA.md](EMBEDDED-TYPE-METADATA.md) | The proposal for `__pack_types`, which every pack now embeds. Read it with `packr inspect`. |

Composition today is `packr compose`, which keeps each component's memory separate:
see [component-composition.md](../component-composition.md).
