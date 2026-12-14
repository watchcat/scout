# Scout landing page redesign

## Objective

Help a first-time visitor understand Scout as one AI assistant for shopping and trips, see why it is useful, and find a working way to try it. Replace the operator-focused explanations with benefits, examples, and honest limits. Keep the README as the technical reference.

## Scope and design

Keep the `/` page in the existing Rust web server. Lead with shopping and travel equally, use Scout’s binocular mark, and build a warm, illustrated editorial design with responsive layouts. Follow the hero with two use cases, a worked delivered-price example, a real trip-page preview, and a concise explanation of where Scout works. Label example prices as examples, explain what Scout cannot verify, and say who makes the final purchase or booking.

Show an actual access action in the hero and at the end. Preserve the server’s known open/full round state and signed-in/signed-out distinction. Don’t offer a sign-in or Telegram link unless it exists. No newsletter, billing, entitlement, or admission changes are part of this page redesign. Retain the shared theme preference, keyboard access, reduced-motion support, and no-JavaScript access links.

## Implementation and verification

- `crates/scout-web/src/index.html`: server-rendered marketing content, layout, and theme tokens. Use semantic headings, links for navigation, and native disclosures.
- `crates/scout-web/src/page.rs`: keep the existing Rust admission renderer and test the visitor states and access links.
- `crates/scout-web/src/lib.rs` and `src/assets/`: serve optimized, same-origin illustrations and retain the actual desktop and mobile trip screenshots.
- Run `cargo test -p scout-web --lib` and `node --test crates/scout-web/src/theme.test.mjs`. In a local browser, check the first screen, access actions, asset loading, native FAQ interaction, and horizontal overflow on desktop and phone widths.
