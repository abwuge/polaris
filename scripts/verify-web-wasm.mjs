#!/usr/bin/env node

import { readFileSync } from "node:fs";

const wasmPath = process.argv[2] || "crates/polaris-web/web/pkg/polaris_web_bg.wasm";
const bytes = readFileSync(wasmPath);

let pos = 8;

function readU8() {
  if (pos >= bytes.length) throw new Error("unexpected end of wasm");
  return bytes[pos++];
}

function readVarU32() {
  let result = 0;
  let shift = 0;
  while (true) {
    const byte = readU8();
    result |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) return result >>> 0;
    shift += 7;
  }
}

function readString() {
  const len = readVarU32();
  const value = bytes.subarray(pos, pos + len).toString("utf8");
  pos += len;
  return value;
}

function valueType(type) {
  switch (type) {
    case 0x70:
      return "funcref";
    case 0x6f:
      return "externref";
    default:
      return `0x${type.toString(16)}`;
  }
}

function readLimits() {
  const flags = readVarU32();
  const min = readVarU32();
  const max = (flags & 1) === 1 ? readVarU32() : null;
  return { min, max };
}

function readTableType() {
  return { element: valueType(readU8()), ...readLimits() };
}

const tables = [];
const exports = [];

while (pos < bytes.length) {
  const sectionId = readU8();
  const sectionSize = readVarU32();
  const sectionEnd = pos + sectionSize;

  if (sectionId === 2) {
    const count = readVarU32();
    for (let i = 0; i < count; i += 1) {
      readString();
      readString();
      const kind = readU8();
      if (kind === 0) {
        readVarU32();
      } else if (kind === 1) {
        tables.push(readTableType());
      } else if (kind === 2) {
        readLimits();
      } else if (kind === 3) {
        readU8();
        readU8();
      } else {
        throw new Error(`unsupported import kind ${kind}`);
      }
    }
  } else if (sectionId === 4) {
    const count = readVarU32();
    for (let i = 0; i < count; i += 1) {
      tables.push(readTableType());
    }
  } else if (sectionId === 7) {
    const count = readVarU32();
    for (let i = 0; i < count; i += 1) {
      exports.push({ name: readString(), kind: readU8(), index: readVarU32() });
    }
  }

  pos = sectionEnd;
}

const externrefsExport = exports.find((entry) => entry.kind === 1 && entry.name === "__wbindgen_externrefs");
if (!externrefsExport) {
  throw new Error("missing __wbindgen_externrefs table export");
}

const externrefsTable = tables[externrefsExport.index];
if (!externrefsTable) {
  throw new Error(`__wbindgen_externrefs points to missing table ${externrefsExport.index}`);
}

if (externrefsTable.element !== "externref") {
  throw new Error(
    `__wbindgen_externrefs points to ${externrefsTable.element} table ${externrefsExport.index}; expected externref`
  );
}

if (externrefsTable.max !== null && externrefsTable.max < externrefsTable.min + 4) {
  throw new Error(
    `__wbindgen_externrefs cannot grow by 4: min=${externrefsTable.min} max=${externrefsTable.max}`
  );
}

console.log(
  `   __wbindgen_externrefs table ${externrefsExport.index}: ${externrefsTable.element}, min=${externrefsTable.min}, max=${externrefsTable.max ?? "unbounded"}`
);
