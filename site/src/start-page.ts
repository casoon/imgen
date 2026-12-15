// Numbers and examples shared by the English and the German start page. The command output is
// captured from the current binary by captures/start.sh; the counts are checked against
// docs/reference/cli.md and docs/reference/mcp.md.
import budget from '../captures/start/budget.txt?raw';
import manifest from '../captures/start/imgen.yaml?raw';
import init from '../captures/start/init.txt?raw';
import models from '../captures/start/models.txt?raw';
import plan from '../captures/start/plan.txt?raw';
import version from '../captures/start/version.txt?raw';

/** The first lines of the manifest `imgen init` writes. */
const manifestExcerpt = manifest
  .split('\n')
  .slice(4)
  .join('\n')
  .trim();

export const captures = {
  init: init.trim(),
  manifest: manifestExcerpt,
  plan: plan.trim(),
  budget: budget.trim(),
  models: models.trim(),
  version: version.trim(),
};

export const commands = {
  install: [
    {
      label: 'sh',
      command:
        "curl --proto '=https' --tlsv1.2 -LsSf https://github.com/casoon/imgen/releases/latest/download/imgen-installer.sh | sh",
    },
    {
      label: 'windows',
      command:
        'powershell -ExecutionPolicy Bypass -c "irm https://github.com/casoon/imgen/releases/latest/download/imgen-installer.ps1 | iex"',
    },
    { label: 'cargo', command: 'cargo install --git https://github.com/casoon/imgen' },
  ],
  firstSteps: `# The token is only needed to generate
export REPLICATE_API_TOKEN="r8_your_token_here"

imgen init my-project
imgen plan my-project --backend replicate
imgen apply my-project --backend replicate`,
  review: `imgen review my-project
imgen select harbor ab12cd34 my-project --approve
imgen export my-project --out dist --size 1920x1080`,
  local: `imgen models --catalog catalogs/local.catalog.json \\
  pull mflux-community/flux2-klein-4b-mflux-q8
imgen apply examples/local-gallery --backend local \\
  --worker worker/imgen_worker.py \\
  --catalog catalogs/local.catalog.json \\
  --engine-params catalogs/mflux.engine-params.json`,
  frontEnds: `cargo install --git https://github.com/casoon/imgen --features http-api,mcp
imgen serve --project my-project   # HTTP API on 127.0.0.1:8750
imgen mcp --project my-project     # MCP tools over stdio`,
  batch: `imgen "A sunset over the ocean" --out sunset.png
imgen --prompt-file prompts.json`,
  crops: `imgen "Fresh orange juice on a kitchen table" \\
  --out img/orangensaft.png --crops web-seo,pin
imgen crop master.png --crops 16x9,1x1,og,linkedin-banner@top
imgen crop --list`,
};

export const stats = {
  projectCommands: '12',
  mcpTools: '5',
  exitCodes: '4',
  releaseTargets: '6',
};
