Source: crates.io proc-macro-error2 2.0.1, SHA-256
11ec05c52be0a07b08061f7dd003e7d7092e0472bc731b4af7bb1ef876109802.
Retain upstream runtime sources and licenses. The only Rust change makes
the existing proc_macro re-export public at its declaration (E0365).
Upstream lint levels are unchanged. The local package omits upstream dev-dependencies, tests (including trybuild), and their targets. Remove this patch
when teloxide's aquamarine dependency resolves to a compatible release.
