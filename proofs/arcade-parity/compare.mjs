import { readFileSync } from "node:fs";
import { createArcadeExecutor } from "@arcgis/core/arcade.js";
import SpatialReference from "@arcgis/core/geometry/SpatialReference.js";
import { setLocale } from "@arcgis/core/intl.js";

// esri/intl reads the machine's locale, which changes the AM and PM text
setLocale("en-US");
const options = { timeZone: "UTC", spatialReference: new SpatialReference({ wkid: 4326 }) };

const [corpusPath, ptolemyPath] = process.argv.slice(2);
const expressions = readFileSync(corpusPath, "utf8").replaceAll("\r\n", "\n").split("\n---\n");
const ptolemy = JSON.parse(readFileSync(ptolemyPath, "utf8"));
if (ptolemy.length !== expressions.length) {
  throw new Error(`${ptolemyPath} has ${ptolemy.length} results for ${expressions.length} expressions`);
}

function canonical(value) {
  if (value === null || value === undefined) return null;
  if (typeof value === "number") return Number.isFinite(value) ? value : String(value);
  if (typeof value === "string" || typeof value === "boolean") return value;
  if (Array.isArray(value)) return value.map(canonical);
  if (typeof value.toArray === "function") return value.toArray().map(canonical);
  if (typeof value.keys === "function" && typeof value.field === "function") {
    return Object.fromEntries(value.keys().map((key) => [key, canonical(value.field(key))]));
  }
  return value.constructor?.name ?? typeof value;
}

function same(esri, ours) {
  if (typeof esri === "number" && typeof ours === "number") {
    return esri === ours || Math.abs(esri - ours) <= 1e-12 * Math.max(Math.abs(esri), Math.abs(ours));
  }
  if (Array.isArray(esri) && Array.isArray(ours)) {
    return esri.length === ours.length && esri.every((item, i) => same(item, ours[i]));
  }
  if (esri && ours && typeof esri === "object" && typeof ours === "object") {
    const keys = Object.keys(esri);
    return keys.length === Object.keys(ours).length && keys.every((key) => same(esri[key], ours[key]));
  }
  return esri === ours;
}

let mismatches = 0;
for (const [i, expression] of expressions.entries()) {
  let esri;
  try {
    const executor = await createArcadeExecutor(expression, { variables: [] });
    esri = { value: canonical(await executor.executeAsync({}, options)) };
  } catch (error) {
    esri = { error: String(error?.message ?? error) };
  }
  const ours = ptolemy[i];
  const agree = "error" in esri ? "error" in ours : "value" in ours && same(esri.value, ours.value);
  if (!agree) {
    mismatches += 1;
    console.log(`${expression}\n  esri:    ${JSON.stringify(esri)}\n  ptolemy: ${JSON.stringify(ours)}`);
  }
}
console.log(`${expressions.length - mismatches} of ${expressions.length} agree`);
process.exitCode = mismatches === 0 ? 0 : 1;
