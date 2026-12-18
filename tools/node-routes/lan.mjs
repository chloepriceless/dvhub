import fs from 'node:fs';
const src = fs.readFileSync(process.argv[2], 'utf8');
const grab = (start) => { const i = src.indexOf(start); const j = src.indexOf(']);', i); return src.slice(i + start.length - 1, j + 1); };
const safe = eval(grab('const LAN_SAFE_ENDPOINTS = new Set(['));
const groups = eval(grab('const ENDPOINT_GROUP = new Map(['));
const bearer = eval(grab('const BEARER_REQUIRED_ENDPOINTS = new Set(['));
const refused = eval(grab('const CONTAINER_REFUSED_ENDPOINTS = new Set(['));
fs.writeFileSync(process.argv[3], JSON.stringify({ safe, groups: Object.fromEntries(groups), bearer, refused }, null, 1));
console.log(safe.length, groups.length, bearer, refused.length);
