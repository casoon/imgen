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
        'A Rust CLI that generates images with any Replicate model, from a single prompt or a JSON batch file.',
      tagline: 'Image generation CLI for Replicate',
      repo: 'casoon/imgen',
      license: 'MIT',
      branch: 'master',
      packages: [
        { label: 'Releases', href: 'https://github.com/casoon/imgen/releases' },
        { label: 'Install script', href: 'https://github.com/casoon/imgen/blob/master/install.sh' },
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
