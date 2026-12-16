import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const srcHtml = path.resolve(__dirname, "../dist/index.html");
const dstHtml = path.resolve(__dirname, "../../assets/dashboard.html");

let html = fs.readFileSync(srcHtml, "utf8");
// Guarantee zero middle dot characters (U+00B7) anywhere in compiled output
html = html.replace(/\u00b7/g, "/");

fs.writeFileSync(dstHtml, html, "utf8");
const sizeKb = (Buffer.byteLength(html, "utf8") / 1024).toFixed(1);
console.log(`[aigate-web] Wrote embedded Vue 3 bundle -> ${dstHtml} (${sizeKb} KB)`);
