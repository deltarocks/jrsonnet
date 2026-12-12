local id(x) = x;
local lazy(x) = function() x;
local arr = [1, 2, 3, 4];
{
  i251: local f(a, b) = [{ id: a }]; [p for i in [0, 1, 2] for p in f(i + 0, 0)],
  idcall: [id(x) for x in arr],
  lazyarg: [f() for f in [lazy(x * 10) for x in arr]],
  objlit: [o.v for o in [{ v: x, w: self.v + x } for x in arr]],
  objw: [o.w for o in [{ v: x, w: self.v + x } for x in arr]],
  closure: [f(1) for f in [function(y) x + y for x in arr]],
  localbind: [t for t in [local y = x * 2; y + x for x in arr]],
  localfn: [g() for g in [local y = x * 2; function() y + x for x in arr]],
  nested: [[x * y for y in arr] for x in arr],
  nestedlazy: [f() for f in std.flattenArrays([[lazy(x * y) for y in arr] for x in arr])],
  cond: [f() for f in [lazy(x) for x in arr if x % 2 == 0]],
  arrlit: [a[1] for a in [[x, x + 1] for x in arr]],
  mixed: [f() for f in [if x == 3 then lazy(x) else (function() x * 100) for x in arr]],
  late: [f() for f in [if x < 3 then (function() 0) else lazy(x) for x in arr]],
  objcomp: [o.k1 + o.k4 for o in [{ ['k' + y]: x * y for y in arr } for x in arr]],
  twofor: [f() for f in [lazy(x + y) for x in arr for y in arr if x != y]],
  destr: [f() for f in [lazy(p[0] + p[1]) for p in [[x, x * 2] for x in arr]]],
  thunkarr: local t = [[x, error 'no'][0] for x in arr]; t,
  assertobj: [o.v for o in [{ assert x > 0, v: x } for x in arr]],
  strfmt: ['%d' % x for x in arr],
  map: std.map(function(f) f(), [lazy(x) for x in arr]),
}
