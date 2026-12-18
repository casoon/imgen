import { renderChart } from '@casoon/chartlet';

type Spec = Record<string, unknown>;

// Diagrams as chartlet specifications in site/diagrams/, rendered at build time
// (pattern from auditmyvisitors/site).
const specs = import.meta.glob<Spec>('../diagrams/*.json', { import: 'default', eager: true });

/**
 * Each diagram is rendered with chartlet's light and its dark theme, and CSS shows the one
 * matching the page. Overriding a few colour variables is not enough: diagrams fill their
 * nodes from role colours, and light text on a light node is unreadable.
 *
 * Both variants then take the theme's tokens (pages-theme >= 0.30): ground, text, lines and
 * font, and every role colour becomes the accent on the diagram node fill, so the drawing
 * follows the page instead of chartlet's own palette. `svg.chartlet-root` outranks
 * chartlet's `.chartlet-root.chartlet-theme-dark`.
 */
const SURFACE_STYLE = `<style>.cl-surface{padding:16px;border:1px solid var(--border);border-radius:var(--r-card);margin-block:1.5rem;background:var(--surface);color:var(--text)}.cl-surface details{overflow-x:auto}.cl-surface>svg{display:block;width:100%;height:auto}.cl-surface svg.chartlet-root{--chartlet-text:var(--text);--chartlet-muted:var(--muted);--chartlet-grid:var(--border);--chartlet-zero:var(--diagram-line);--chartlet-accent:var(--diagram-accent);--chartlet-background:var(--surface);--chartlet-node:var(--diagram-node);--chartlet-lane:var(--bg-deep);--chartlet-lane-head:var(--bg-sunken);--chartlet-shadow:transparent;--chartlet-role-gray:var(--diagram-line);--chartlet-role-gray-fill:var(--diagram-node);--chartlet-role-blue:var(--diagram-accent);--chartlet-role-blue-fill:var(--diagram-node);--chartlet-role-green:var(--diagram-accent);--chartlet-role-green-fill:var(--diagram-node);--chartlet-role-amber:var(--diagram-accent);--chartlet-role-amber-fill:var(--diagram-node);--chartlet-role-teal:var(--diagram-accent);--chartlet-role-teal-fill:var(--diagram-node);--chartlet-role-violet:var(--diagram-accent);--chartlet-role-violet-fill:var(--diagram-node);--chartlet-role-red:var(--diagram-accent);--chartlet-role-red-fill:var(--diagram-node);font-family:var(--font-sans)}.cl-light{color-scheme:light}.cl-dark{display:none;color-scheme:dark}:root[data-theme=dark] .cl-light{display:none}:root[data-theme=dark] .cl-dark{display:block}@media (prefers-color-scheme:dark){:root:not([data-theme=light]) .cl-light{display:none}:root:not([data-theme=light]) .cl-dark{display:block}}.cl-narrow{display:none}@media (max-width:640px){.cl-wide{display:none}.cl-narrow{display:revert}}</style>`;

/**
 * chartlet draws the start and end node of a flow as a polygon (two half circles of eight
 * steps each), so the curve shows facets. Each such polyline — 19 points, closed, both arcs
 * starting on the same x — becomes a path with true arcs; class and tooltip stay.
 */
function roundPills(svg: string): string {
  return svg.replace(
    /<polyline points="([^"]+)"([^>]*?)(\/>|>([\s\S]*?)<\/polyline>)/g,
    (match, raw: string, attrs: string, _end: string, body: string | undefined) => {
      const points = raw.split(' ').map((pair) => pair.split(',').map(Number));
      if (points.length !== 19 || points[0][0] !== points[8][0] || raw.split(' ')[0] !== raw.split(' ')[18]) {
        return match;
      }
      const xs = points.map((p) => p[0]);
      const ys = points.map((p) => p[1]);
      const [left, right, top, bottom] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
      const r = (bottom - top) / 2;
      const d = `M${left + r},${top}H${right - r}A${r},${r} 0 0 1 ${right - r},${bottom}H${left + r}A${r},${r} 0 0 1 ${left + r},${top}Z`;
      return body === undefined ? `<path d="${d}"${attrs}/>` : `<path d="${d}"${attrs}>${body}</path>`;
    },
  );
}

export interface DiagramOptions {
  /**
   * `html` (default): the figure with chartlet's focus control and data table, for the docs.
   * `svg`: the figure alone, for the start page; its title and description stay in the SVG.
   */
  format?: 'html' | 'svg';
  /** Also render a portrait version of a flow chart for narrow screens (≤ 640 px). */
  narrow?: { width: number; height: number };
}

/** A diagram from site/diagrams/<name>.json. */
export function diagram(name: string, options: DiagramOptions = {}): string {
  const spec = specs[`../diagrams/${name}.json`];
  if (!spec) throw new Error(`unknown diagram: ${name}`);
  const { format = 'html', narrow } = options;
  const variants = (layout: Spec, id: string) =>
    (['light', 'dark'] as const)
      .map((theme) => {
        const { content, warnings } = renderChart(
          { ...layout, theme },
          { format, table: 'details', idPrefix: `${id}-${theme}` },
        );
        for (const warning of warnings) console.warn(`[diagram ${id}, ${theme}] ${warning.trim()}`);
        return `<div class="cl-surface cl-${theme}">${roundPills(content)}</div>`;
      })
      .join('');
  if (!narrow) return `${SURFACE_STYLE}${variants(spec, name)}`;
  const portrait = {
    ...spec,
    ...narrow,
    flow: { ...(spec.flow as Spec), orientation: 'portrait' },
  };
  return `${SURFACE_STYLE}<div class="cl-wide">${variants(spec, name)}</div><div class="cl-narrow">${variants(portrait, `${name}-narrow`)}</div>`;
}
