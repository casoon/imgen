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
    { label: 'cargo', command: 'cargo install imgen-cli' },
  ],
  firstImage: `# 1. Check the install
imgen --version

# 2. Store the key of the provider (Replicate, the default, shown here)
export REPLICATE_API_TOKEN="r8_your_token_here"
# On macOS the key can sit in the keychain instead:
# security add-generic-password -a "$USER" -s REPLICATE_API_TOKEN -w

# 3. Generate an image
imgen "A sunset over the ocean" --out sunset.png

# Same prompt with Gemini (needs GEMINI_API_KEY)
imgen "A sunset over the ocean" --provider gemini --out sunset-gemini.png`,
  edit: `imgen --provider gemini "Same scene in deep winter, snow on the ground" \\
  --image leuchtturm.png --out leuchtturm-winter.png`,
  video: `imgen video "A lighthouse in a storm, waves crashing" --out storm.mp4
imgen video "Slow orbit around the Earth" --image earth.png --out earth.mp4 \\
  --provider higgsfield --duration 8
imgen video "Slow orbit around the Earth" --image earth.png --estimate`,
  layers: `imgen layers photo.jpg --out-dir public/parallax --subjects "person, bike" --webp
# writes layer-00-background.webp, layer-01-person.webp,
# layer-02-bike.webp and layers.json into public/parallax/`,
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
  mixedBatch: `{
  "defaults": { "provider": "gemini", "webp": 80 },
  "jobs": [
    { "prompt": "A mountain landscape", "out": "images/mountain.png" },
    { "prompt": "A coffee shop interior", "out": "images/coffee.png", "provider": "replicate" },
    { "prompt": "A neon street", "out": "images/neon.png", "provider": "higgsfield", "model": "z-image/turbo" }
  ]
}`,
  crops: `imgen "Fresh orange juice on a kitchen table" \\
  --out img/orangensaft.png --crops web-seo,pin
imgen crop master.png --crops 16x9,1x1,og,linkedin-banner@top
imgen crop --list`,
};

export const stats = {
  providers: '3',
  projectCommands: '12',
  mcpTools: '5',
  exitCodes: '4',
  releaseTargets: '6',
};
