// Bundles each CLI entry point into one file for plain `node` (04 §8). HiGHS (D73) stays out of the bundle and loads
// from node_modules at run time, with its WebAssembly file beside it; the standings tool runs without it if it's missing.
import { build } from 'esbuild';

await build({
  entryPoints: {
    simulate: 'packages/cli/src/simulate.ts',
    standings: 'packages/cli/src/standings.ts',
  },
  outdir: 'packages/cli/dist',
  outExtension: { '.js': '.mjs' },
  bundle: true,
  platform: 'node',
  format: 'esm',
  target: 'node20',
  legalComments: 'none',
  external: ['highs'],
  logLevel: 'info',
});
