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
        'A Rust CLI that generates images from a text prompt with Replicate, Google Gemini or Higgsfield, splits photos into parallax layers, and builds image series from a project manifest. Also a library, an HTTP API and an MCP server.',
      tagline: 'Generate images from the command line',
      repo: 'casoon/imgen',
      license: 'MIT',
      branch: 'master',
      packages: [
        { label: 'Releases', href: 'https://github.com/casoon/imgen/releases' },
        { label: 'Installation', href: 'https://casoon.github.io/imgen/docs/getting-started/installation/' },
      ],
      favicon: { svg: '/favicon.svg' },
      logo: { light: '/imgen-logo-light.svg', dark: '/imgen-logo-dark.svg', alt: 'imgen', height: 28 },
      mdxComponents: './src/mdx-components.ts',
      docsGroups: {
        'getting-started': 'Getting started',
        guides: 'Guides',
        reference: 'Reference',
      },
    }),
  ],
});
