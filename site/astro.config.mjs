// @ts-check
import casoonPages from '@casoon/pages-theme';
import { defineConfig } from 'astro/config';

// Project page: https://casoon.github.io/imgen/ — `base` is the GitHub Pages path.
export default defineConfig({
  site: 'https://casoon.github.io/imgen',
  base: '/imgen/',
  integrations: [
    casoonPages({
      name: 'imgen',
      casoon: { path: '/ki-automatisierung/', label: 'KI-Automatisierung' },
      description:
        'A Rust CLI that builds image series from a project manifest: plan, apply, review and export, with Replicate or an experimental local backend. Also a library, an HTTP API and an MCP server.',
      tagline: 'Image series build system for the command line',
      repo: 'casoon/imgen',
      license: 'MIT',
      branch: 'master',
      packages: [
        { label: 'Releases', href: 'https://github.com/casoon/imgen/releases' },
        { label: 'Installation', href: 'https://casoon.github.io/imgen/docs/getting-started/installation/' },
      ],
      mdxComponents: './src/mdx-components.ts',
      docsGroups: {
        'getting-started': 'Getting started',
        guides: 'Guides',
        reference: 'Reference',
      },
    }),
  ],
});
