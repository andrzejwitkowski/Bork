"""Writes tools/bench_adaptive/extra/http_*.bork.in (#502). usage: gen.py <output dir>"""
import sys

NODE = '''class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}
class Holder {
    nodes: Vec<Ref<Node>>
}

fun build(h: &rw Holder, n: i32) {
    val first: Ref<Node> = Node(0, None, None)
    h.nodes.push(first)
    var i = 1
    while (i < n) {
        val prev = h.nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        if val p = prev {
            p.back = cur
        }
        h.nodes.push(cur)
        i = i + 1
    }
}
'''
MAKE = '''fun make(n: i32): Ref<Holder> {
    var o = Holder(vecNew())
    build(&rw o, n)
    val keep: Ref<Holder> = move o
    return keep
}
'''
ISO = '''fun request(r: i32) {
    val a: ArenaRef<Node> = Node(r, None, None)
    val b: ArenaRef<Node> = Node(r, a, None)
    if val x = a {
        x.back = b
    }
}
'''
CYCLE = ISO.replace('r: i32)', 'r: i32, e: Ref<Node>)').replace('Node(r, None, None)', 'Node(r, e, None)')
LINK = '''fun request(r: i32, e: Ref<Node>) {
    val a: ArenaRef<Node> = Node(r, e, None)
    val b: ArenaRef<Node> = Node(r, a, None)
}
'''
GROW = '''fun grow(h: &rw Holder, i: i32) {
    val prev = h.nodes.get(i - 1)
    val cur: ArenaRef<Node> = Node(i, prev, None)
    if val p = prev {
        p.back = cur
    }
    h.nodes.push(cur)
}
'''
DYN = '    var o = Holder(vecNew())\n    build(&rw o, n)\n'
LEX = '''    var nodes: Vec<Ref<Node>> = vecNew()
    val first: Ref<Node> = Node(0, None, None)
    nodes.push(first)
    var i = 1
    while (i < n) {
        val prev = nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        if val p = prev {
            p.back = cur
        }
        nodes.push(cur)
        i = i + 1
    }
'''
TWO = '''    val ca = make(n / 2)
    val cb = make(n / 2)
    if val ha = ca {
        if val hb = cb {
            val x = ha.nodes.get(0)
            val y = hb.nodes.get(0)
            if val p = x {
                p.next = move y
            }
'''
END = '''        }
    }
'''
READ = '''        val x = %s.get(at)
        if val y = x {
            seen = seen + 1
        }
'''
SEND = '''        val e = %s.get(at)
        request(r, e)
'''
WRITE = '''        w = w + 1
        if (w == @EVERY@) {
            w = 0
            val x = o.nodes.get(at)
            val y = o.nodes.get(n - 1 - at)
            if val p = x {
                p.back = move y
            }
        }
'''
FROM_A = '''        if val ha = %s {
            val e = ha.nodes.get(at / 2)
            request(r, e)
        }
'''


def program(what, funs, setup, body, params='', n='@N@'):
    return f'''// HTTP-like (#502), not part of the 32-workload matrix: {what}
// To 1001: a cache of N linked nodes is built. To 1002: REP requests.{params}
// expect-off-stdout: 1001\\n1002\\n@REP@\\n
{NODE}{funs}
fun main(): i32 {{
    val n = {n}
{setup}    var d = 0
    while (d < 8192) {{
        d = d + 1
    }}
    var r = 0
    var at = 0
    var seen = 0
    var w = 0
    println(1001)
    while (r < @REP@) {{
{body}        at = at + 7
        if (at >= n) {{
            at = at - n
        }}
        r = r + 1
    }}
    println(1002)
    println(r)
    return 0
}}
'''


ROOT = '''    var roots: Vec<Ref<Holder>> = vecNew()
    val cache = make(n)
    roots.push(move cache)
'''
FROM_ROOT = '''        val h = roots.get(0)
        if val k = h {
            val e = k.nodes.get(at)
            request(r, e)
        }
'''
MOVE = '''        val kept = roots.get(from)
        roots.set(1 - from, kept)
        roots.set(from, None)
        from = 1 - from
'''
MANY = '''    var caches: Vec<Ref<Holder>> = vecNew()
    var c = 0
    while (c < @CACHES@) {
        val one = make(n)
        caches.push(one)
        c = c + 1
    }
    c = 0
'''
MANY_BODY = '''        val h = caches.get(c)
        if val k = h {
            val e = k.nodes.get(at)
            request(r, e)
        }
        c = c + 1
        if (c == @CACHES@) {
            c = 0
        }
'''
DECOYS = '''    var decoys: Vec<Ref<Node>> = vecNew()
    var i = 0
    while (i < 200) {
        val one: Ref<Node> = Node(i, None, None)
        decoys.push(one)
        i = i + 1
    }
'''
HALF = '''        if (r == @REP@ / 2) {
%s        }
'''
CUT = '''            if val ha = ca {
                val x = ha.nodes.get(0)
                if val p = x {
                    p.next = None
                }
            }
'''
P = {
    'independent': ('requests that never touch the cache', ISO, DYN, '        request(r)\n'),
    'read_lexical': ('requests that read a cache held by a Vec in a lexical arena', ISO, LEX, '        request(r)\n' + READ % 'nodes'),
    'link_lexical': ('acyclic requests that hold a reference to a lexical cache', LINK, LEX, SEND % 'nodes'),
    'cycle_lexical': ('requests that leave a dead cycle pointing at a lexical cache', CYCLE, LEX, SEND % 'nodes'),
    'read_dynamic': ('requests that read a cache held by a Vec in a dynamic arena', ISO, DYN, '        request(r)\n' + READ % 'o.nodes'),
    'read_only': ('nothing but reads of a dynamic cache', '', DYN, READ % 'o.nodes'),
    'link_dynamic': ('acyclic requests that hold a reference to a dynamic cache', LINK, DYN, SEND % 'o.nodes'),
    'cycle_dynamic': ('requests that leave a dead cycle pointing at a dynamic cache', CYCLE, DYN, SEND % 'o.nodes'),
    'move_dynamic': ('cycle_dynamic, with the reference moved into the request', CYCLE.replace('Node(r, e, None)', 'Node(r, move e, None)'), DYN, SEND.replace('(r, e)', '(r, move e)') % 'o.nodes'),
    'write_dynamic': ('cycle_dynamic, and every EVERY-th request changes a link between old nodes', CYCLE, DYN, SEND % 'o.nodes' + WRITE),
    'grow_dynamic': ('cycle_dynamic, and every request adds a node to the cache', CYCLE + GROW, DYN, SEND % 'o.nodes' + '        grow(&rw o, n + r)\n'),
    'many_caches': ('CACHES independent caches of N nodes, one per request in turn', CYCLE + MAKE, MANY, MANY_BODY),
    'cross_edge': ('two caches, an edge from one into the other, cut half way', CYCLE + MAKE, TWO + END, FROM_A % 'ca' + HALF % CUT),
    'cross_cycle': ('two caches on one cycle, cut half way', CYCLE + MAKE,
                    TWO + '            val u = ha.nodes.get(0)\n            val v = hb.nodes.get(0)\n            if val q = v {\n                q.next = move u\n            }\n' + END, FROM_A % 'cb' + HALF % CUT),
    'root_moves': ('every request moves the root of the cache to another variable, the graph does not change', CYCLE + MAKE,
                   ROOT + '    roots.push(None)\n    var from = 0\n', FROM_ROOT.replace('get(0)', 'get(from)') + MOVE),
    'decoys': ('cycle_dynamic behind 200 older arenas that have a root and reach nothing', CYCLE, DECOYS + DYN, SEND % 'o.nodes'),
}
CHAIN = '''fun cut(head: Ref<Node>, steps: i32) {
    var at: Vec<Ref<Node>> = vecNew()
    at.push(head)
    var i = 0
    while (i < steps) {
        val here = at.get(0)
        if val p = here {
            val after = p.back
            at.set(0, after)
        }
        i = i + 1
    }
    val last = at.get(0)
    if val p = last {
        val tail = p.back
        p.back = None
        if val q = tail {
            q.next = None
        }
    }
}
'''
P['chain_cut'] = ('the holder keeps only the head of the linked nodes; half way the second half is cut off and dies', CYCLE + CHAIN,
                  DYN + '''    var i = 1
    while (i < n) {
        o.nodes.set(i, None)
        i = i + 1
    }
''', '''        val head = o.nodes.get(0)
        if val h = head {
            val e = h.back
            request(r, e)
        }
''' + HALF % '            val top = o.nodes.get(0)\n            cut(top, n / 2)\n')
# A returned object is rooted in the caller for good, so only a function that owns its cache can lose it.
SERVE = '''fun serve(n: i32, reqs: i32) {
    var o = Holder(vecNew())
    build(&rw o, n)
%s    var r = 0
    var at = 0
    while (r < reqs) {
        val e = o.nodes.get(at)
        request(r, e)
        at = at + 7
        if (at >= n) {
            at = at - n
        }
        r = r + 1
    }
}
'''
HOME = '''    val keep: Ref<Holder> = move o
    if val h = keep {
        var i = 0
        while (i < n) {
            val x = h.nodes.get(i)
            if val p = x {
                val own: Ref<Holder> = keep
                p.home = move own
            }
            i = i + 1
        }
    }
'''
for name, what, home in (('root_loss', 'the cache loses its last root', ''), ('root_cycle', 'the same, and every node points back at the holder, so no count falls to zero', HOME)):
    s = program(f'half of the requests, then {what}, and the other half use a new cache (both are built after 1001)', CYCLE + SERVE % home, '',
                '        if (r == 0) {\n            serve(n, @REP@ / 2)\n        }\n        if (r == @REP@ / 2) {\n            serve(n, @REP@ / 2)\n        }\n')
    if home:
        s = s.replace('    back: Ref<Node>\n}', '    back: Ref<Node>\n    home: Ref<Holder>\n}').replace(', None)\n', ', None, None)\n').replace('o.nodes.get(at)', 'cached(keep, at)')
        s = s.replace('fun serve', '''fun cached(keep: Ref<Holder>, at: i32): Ref<Node> {
    if val h = keep {
        return h.nodes.get(at)
    }
    return None
}
fun serve''')
    open(f'{sys.argv[1]}/http_{name}.bork.in', 'w').write(s)
for name, (what, funs, setup, body) in P.items():
    params = {'write_dynamic': ' EVERY: requests per write.', 'many_caches': ' CACHES: their number.'}.get(name, '')
    text = program(what, funs, setup, body, params)
    open(f'{sys.argv[1]}/http_{name}.bork.in', 'w').write(text)
    if name == 'read_only':  # the last generation of the build is still pending when the reads start
        a, b = text.index('    var d = 0'), text.index('    var r = 0')
        open(f'{sys.argv[1]}/http_{name}_pending.bork.in', 'w').write(text[:a] + text[b:])
