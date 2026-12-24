((input, exchange, markdown) => {
  delete globalThis.input;
  delete globalThis.exchange;
  delete globalThis.markdown;
  const {code, path, selections, types, project: inProject} = JSON.parse(input);
  const edits = [];
  const request = args => JSON.parse(exchange(JSON.stringify(args)));
  let groupId = 0;
  const review = {group: reason => Object.freeze({reason, id: ++groupId})};
  const documents = new Map();

  function document(key, name, selected = []) {
    if (documents.has(key)) return documents.get(key);
    let source, starts, blocks;
    function read() {
      if (source === undefined) {
        source = request({read: key});
        starts = [0];
        for (let i = source.indexOf('\n'); i !== -1; i = source.indexOf('\n', i + 1)) starts.push(i + 1);
      }
      return source;
    }
    function lineAt(at) {
      read();
      let lo = 0, hi = starts.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        if (starts[mid] <= at) lo = mid + 1; else hi = mid;
      }
      return lo;
    }
    function range(start, stop) {
      return {
        start,
        get end() { return stop ?? read().length; },
        get startLine() { return lineAt(start); },
        get endLine() { return lineAt(Math.max(start, this.end - 1)); },
        get text() { return read().slice(start, this.end); },
        slice(a, b = this.end - start) {
          if (!Number.isInteger(a) || !Number.isInteger(b) || a < 0 || b < a || start + b > this.end)
            throw RangeError('Invalid relative range');
          return range(start + a, start + b);
        },
        findAll(pattern) {
          if (typeof pattern === 'string') pattern = new RegExp(RegExp.escape(pattern), 'gu');
          else pattern = new RegExp(pattern.source, pattern.global ? pattern.flags : pattern.flags + 'g');
          return Array.from(this.text.matchAll(pattern), m => this.slice(m.index, m.index + m[0].length));
        },
        propose(text, {reason, group} = {}) {
          if (typeof text !== 'string') throw TypeError('Expected replacement text');
          if (text === this.text) return;
          edits.push({key, start, end: this.end, text, reason: group?.reason ?? reason, group: group?.id});
        }
      };
    }
    const doc = range(0);
    Object.assign(doc, {
      path: name, selections: selected.map(([a,b]) => range(a,b)),
      line(n) { return this.lines(n,n); },
      lines(a,b) {
        const text = read();
        if (!Number.isInteger(a) || !Number.isInteger(b) || a < 1 || b < a || b > starts.length)
          throw RangeError('Invalid line numbers');
        let end = b === starts.length ? text.length : starts[b] - 1;
        if (text[end-1] === '\r') end--;
        return range(starts[a-1], end);
      },
      blocks() {
        if (blocks) return blocks;
        const rows = JSON.parse(markdown(read()));
        if (!rows) throw RangeError('Too many Markdown elements');
        const stack = [{children: []}];
        for (const [depth, block, type, a, b, level] of rows) {
          const node = Object.assign(range(a,b), {type, children: []});
          if (level) node.level = level;
          const parent = stack[depth];
          if (block) {
            const spans = [];
            node.spans = () => spans;
            parent.children.push(node);
          } else (parent.spans?.() ?? parent.children).push(node);
          stack[depth+1] = node;
        }
        return blocks = stack[0].children;
      }
    });
    documents.set(key, doc);
    return doc;
  }
  const current = document(null, path, selections);
  const project = inProject ? {
    files(glob = '**') { return request({glob}).map(p => document(p, p)); },
    file(path) {
      const doc = document(path, path);
      void doc.text;
      return doc;
    }
  } : null;
  const globals = {current, project, review};
  for (const [name, keys] of Object.entries(types))
    globals[name] = Object.freeze(Object.fromEntries(keys.map(k => [k,k])));
  const result = Function(...Object.keys(globals), '"use strict";\n' + code)(...Object.values(globals));
  if (result instanceof Promise) throw TypeError('Use synchronous code');
  return JSON.stringify({finished: {result: result ?? null, edits}});
})(input, exchange, markdown)
