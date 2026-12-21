#!/usr/bin/env node
// getConfigDefinition() und ALLOWED_CONFIG_ROOTS aus Node (@ Ref) für dvhub-api (GET /api/config `definition`,
// Wurzel-Prüfung beim Speichern). Ausgabe: crates/dvhub-api/data/config-definition.json.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-oracle/config-definition.mjs
import path from 'node:path';
import { REF, refCommit, importRef, writeJson, HERE } from './lib.mjs';

const m = await importRef('config-model.js');
const r = await importRef('routes-api.js');
const OUT = path.join(HERE, '../../crates/dvhub-api/data/config-definition.json');
writeJson(OUT, { ref: refCommit(), definition: m.getConfigDefinition(), allowedConfigRoots: [...r.ALLOWED_CONFIG_ROOTS] });
console.log(`config-definition → ${OUT} (Referenz ${REF})`);
