import { readFileSync } from 'node:fs';

import sitemap from '@astrojs/sitemap';
import { defineConfig } from 'astro/config';

import { rehypeCode, rehypeLinks } from './src/lib/rehype-docs.mjs';

// The version the site shows is the crate's own, read out of its manifest. Written by hand it
// was a second copy that nothing checked, and it sat at 0.1.0 after the crate went to 0.2.0.
const manifest = readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8');
const version = /^\[package\][^[]*?^version\s*=\s*"([^"]+)"/m.exec(manifest)?.[1];
if (!version) throw new Error('no [package] version found in ../Cargo.toml');

export default defineConfig({
  site: 'https://totlang.dev',
  vite: { define: { __TOT_VERSION__: JSON.stringify(version) } },
  // public/robots.txt points at /sitemap-index.xml, so one has to exist.
  integrations: [sitemap({ filter: (page) => !page.endsWith('/404/') })],
  // Directory output: /docs is docs/index.html rather than docs.html. Whatever serves this
  // needs a matching directory-index fallback — see "Deploying" in README.md.
  build: { format: 'directory' },
  markdown: {
    // Shiki is driven from rehypeCode instead, so that tot can be highlighted by its own
    // tokeniser and everything else by Shiki, both wrapped in the same chrome.
    syntaxHighlight: false,
    rehypePlugins: [rehypeCode, rehypeLinks],
  },
});
