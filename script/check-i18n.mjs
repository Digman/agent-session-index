// 检查界面文字的中英文是否齐全：
// 1. 网页 web/app.js 中的中文只能写在 t('…') 的第一个参数里，注释、带“i18n: 仅中文”标记的行除外；
//    每个 t('…') 的中文原文在 web/i18n.js 的 EN 中都有译文，EN 中没有用不到的译文。
// 2. 后端 src/ 中(测试代码除外)的中文字符串只能是 tr("中文", "English") 或 t!("中文", "English", …) 的第一个参数；
//    expect() 中的崩溃说明、属性里的说明和带“i18n: 仅中文”标记的行除外。
// 用法：node script/check-i18n.mjs，有问题时逐条列出并以状态 1 退出。

import { readFileSync, readdirSync } from 'node:fs';
import { EN } from '../web/i18n.js';

const file = new URL('../web/app.js', import.meta.url);
const src = readFileSync(file, 'utf8');
const CJK = /[　-〿㐀-鿿＀-￯]/;
const lineOf = (i) => src.slice(0, i).split('\n').length;
const exempt = new Set(src.split('\n').flatMap((l, i) => (l.includes('i18n: 仅中文') ? [i + 1] : [])));

const problems = [];
const used = new Set();

/** 读取 i 处开始的单引号或双引号字符串，返回 [内容, 结束位置]。 */
function readQuoted(i) {
  const q = src[i];
  let out = '';
  for (let j = i + 1; j < src.length; j++) {
    if (src[j] === '\\') {
      out += src[j + 1] === 'n' ? '\n' : src[j + 1];
      j++;
    } else if (src[j] === q) {
      return [out, j + 1];
    } else {
      out += src[j];
    }
  }
  throw new Error(`第 ${lineOf(i)} 行的字符串没有结束`);
}

/** 字符串紧跟在独立的 t( 之后时是界面文字的原文；get(、set( 等方法调用不算。 */
const isKey = (i) => src.slice(Math.max(0, i - 2), i) === 't(' && !/[\w.$]/.test(src[i - 3] ?? '');

/** 扫描代码，跳过注释，检查其中的字符串；inExpr 为真时扫描模板字符串里的 ${…}，遇到配对的 } 返回。 */
function scan(i, inExpr) {
  let depth = 0;
  while (i < src.length) {
    const c = src[i];
    if (c === '/' && src[i + 1] === '/') {
      i = src.indexOf('\n', i);
      if (i < 0) return src.length;
    } else if (c === '/' && src[i + 1] === '*') {
      i = src.indexOf('*/', i) + 2;
    } else if (c === "'" || c === '"') {
      const [text, end] = readQuoted(i);
      if (isKey(i)) {
        used.add(text);
        if (!(text in EN)) problems.push(`第 ${lineOf(i)} 行：缺少英文译文：${text}`);
      } else if (CJK.test(text) && !exempt.has(lineOf(i))) {
        problems.push(`第 ${lineOf(i)} 行：中文没有写在 t() 中：${text.slice(0, 60)}`);
      }
      i = end;
    } else if (c === '`') {
      i = scanTemplate(i);
    } else {
      if (inExpr && c === '{') depth++;
      if (inExpr && c === '}') {
        if (depth === 0) return i + 1;
        depth--;
      }
      i++;
    }
  }
  return i;
}

/** 扫描 i 处开始的模板字符串：文字部分不能有中文，${…} 中的代码继续检查。 */
function scanTemplate(i) {
  if (isKey(i)) problems.push(`第 ${lineOf(i)} 行：t() 的原文不能用模板字符串，变量请写成 {名称} 占位`);
  let j = i + 1;
  let text = '';
  while (j < src.length) {
    const c = src[j];
    if (c === '\\') {
      text += src[j + 1];
      j += 2;
    } else if (c === '`') {
      if (CJK.test(text) && !exempt.has(lineOf(i))) problems.push(`第 ${lineOf(i)} 行：中文没有写在 t() 中：${text.slice(0, 60)}`);
      return j + 1;
    } else if (c === '$' && src[j + 1] === '{') {
      j = scan(j + 2, true);
    } else {
      text += c;
      j++;
    }
  }
  throw new Error(`第 ${lineOf(i)} 行的模板字符串没有结束`);
}

scan(0, false);

for (const key of Object.keys(EN)) {
  if (!used.has(key)) problems.push(`EN 中有用不到的译文：${key}`);
}

// ---- 后端 ----

/** 检查一个 Rust 源文件；#[cfg(test)] 之后是测试代码，不检查。 */
function checkRust(path) {
  const full = readFileSync(path, 'utf8');
  const code = full.split('#[cfg(test)]')[0];
  const zhOnly = new Set(code.split('\n').flatMap((l, n) => (l.includes('i18n: 仅中文') ? [n + 1] : [])));
  const lineAt = (i) => code.slice(0, i).split('\n').length;
  let i = 0;
  while (i < code.length) {
    const c = code[i];
    if (c === '/' && code[i + 1] === '/') {
      i = code.indexOf('\n', i);
      if (i < 0) break;
    } else if (c === '/' && code[i + 1] === '*') {
      i = code.indexOf('*/', i) + 2;
    } else if (c === "'") {
      // 字符字面量('a'、'\''、'"')整个跳过；其余是生命周期标注，只跳过引号。
      const m = code.slice(i).match(/^'(?:\\.|[^\\'])'/);
      i += m ? m[0].length : 1;
    } else if (c === '"') {
      let j = i + 1;
      while (j < code.length && code[j] !== '"') j += code[j] === '\\' ? 2 : 1;
      const text = code.slice(i + 1, j);
      const before = code.slice(0, i).trimEnd();
      const allowed = /(?:\btr\(|\bt!\()$/.test(before) || /\.expect\($/.test(before) || /reason\s*=$/.test(before);
      if (CJK.test(text) && !allowed && !zhOnly.has(lineAt(i))) {
        problems.push(`${path}:${lineAt(i)}：中文没有写在 tr() 或 t!() 中：${text.slice(0, 60)}`);
      }
      i = j + 1;
    } else {
      i++;
    }
  }
}

const rustFiles = readdirSync(new URL('../src', import.meta.url), { recursive: true })
  .filter((f) => f.endsWith('.rs') && !f.endsWith('tests.rs'))
  .map((f) => new URL(`../src/${f}`, import.meta.url).pathname);
rustFiles.forEach(checkRust);

if (problems.length) {
  console.error(problems.join('\n'));
  console.error(`共 ${problems.length} 个问题`);
  process.exit(1);
}
console.log(`界面文字检查通过：网页 ${used.size} 条文字都有英文译文，后端 ${rustFiles.length} 个源文件的中文都有英文`);
