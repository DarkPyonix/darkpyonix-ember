// The Ember client's `main` on iOS.
//
// iOS starts a bundle at a C `main`, and everything this one does is hand over to the Rust
// side (`src/app/ios.rs`), which owns the loop here the way it does on a desktop: there is no
// Activity and no page, so the application is one executable with the renderer linked into it.
int compose_rust_ios_main(void);

int main(void) { return compose_rust_ios_main(); }
