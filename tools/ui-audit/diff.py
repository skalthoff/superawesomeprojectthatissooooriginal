import json, sys, re
ref = json.load(open(sys.argv[1])); rs = json.load(open(sys.argv[2]))
R = {s['name']: s for s in ref['steps']}
def keydiff(a, b, pre=''):
    out = []
    if isinstance(a, dict) and isinstance(b, dict):
        for k in a:
            if k not in b: out.append(pre + k)
            else: out += keydiff(a[k], b[k], pre + k + '.')
    elif isinstance(a, list) and isinstance(b, list) and a and b: out += keydiff(a[0], b[0], pre + '[].')
    return out
skip = re.compile(r'^/(web|favicon)')
for s in rs['steps']:
    r = R.get(s['name'], {'requests': [], 'console': [], 'errors': [], 'notes': []})
    lines = []
    key = lambda e: (e['method'], re.sub(r'\.(ts|mp4|m4s|aac|vtt)$', '.seg', re.sub(r'/\d+\.(ts|mp4|m4s)', '/N.seg', e['path'])).lower())
    rk = {}; [rk.setdefault(key(e), e) for e in r['requests']]
    sk = {}; [sk.setdefault(key(e), e) for e in s['requests']]
    for e in s['requests']:
        if isinstance(e['status'], str) or e['status'] >= 400:
            ref_e = rk.get(key(e)); lines.append(f"  BAD {e['status']} {e['method']} {e['path']}?{e.get('query','')}  (ref: {ref_e['status'] if ref_e else 'not requested'})")
    for k, e in rk.items():
        if k not in sk and not k[0].startswith('WS'): lines.append(f"  ONLY-REF {e['method']} {e['path']}?{e.get('query','')} -> {e['status']}")
    for k, e in sk.items():
        if k not in rk and not k[0].startswith('WS') and not (isinstance(e['status'], str) or e['status'] >= 400): lines.append(f"  ONLY-RS {e['method']} {e['path']}?{e.get('query','')} -> {e['status']}")
    wr = {e['path'] for e in r['requests'] if e['method'].startswith('WS')}; ws = {e['path'] for e in s['requests'] if e['method'].startswith('WS')}
    if wr - ws: lines.append(f"  WS missing: {sorted(wr - ws)}")
    seen = set()
    for k, e in sk.items():
        if k in rk and 'shape' in e and 'shape' in rk[k]:
            m = [x for x in keydiff(rk[k]['shape'], e['shape']) if x not in seen]
            if m: seen.update(m); lines.append(f"  MISSING-FIELDS {e['method']} {e['path']}: {', '.join(m[:25])}{' …' if len(m) > 25 else ''}")
    rc = set(r['console'] + r['errors'])
    for c in s['console'] + s['errors']:
        if c not in rc: lines.append(f"  CONSOLE {c[:250]}")
    if s['notes'] != r['notes']:
        lines.append(f"  notes rs : {s['notes']}"); lines.append(f"  notes ref: {r['notes']}")
    if lines: print(f"## {s['name']}"); print('\n'.join(lines))
