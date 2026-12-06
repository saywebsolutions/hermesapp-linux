# Fake token values in test fixtures

When a test builds a 'Song' or another struct with a 'token' field ('src/pandora.rs'), use a short dummy value like '"t"' or '"a"', as 'src/pandora/tests.rs' and 'src/settings.rs' do. The factory's secret scanner flags values such as '"secret-track-token"' as a hard-coded credential, and the change is rejected even though every check passed.

Seen in: `src/pandora/tests.rs`, `src/settings.rs`, `src/pandora.rs` (#33)
