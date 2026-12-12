local o = { ['k' + i]: i for i in std.range(0, 3) } + { plain: 'p' };
local k = 'k' + 2;
local long = std.join('', ['abcdefghij' for _ in std.range(0, 20)]);
{
  index: o[k],
  index_twice: [o[k], ({ k2: 'x' } + o)[k]],
  in_hit: k in o,
  in_miss: ('z' + 1) in o,
  has_hit: std.objectHas(o, 'pla' + 'in'),
  has_miss: std.objectHas(o, 'never' + '-a-field'),
  has_all: std.objectHasAll(o { hidden:: 1 }, 'hid' + 'den'),
  eq_loose_flat: ('a' + 'b') == 'ab',
  eq_loose_loose: std.substr('xabc', 1, 3) == ('a' + 'bc'),
  eq_tree: (long + long) == std.join('', [long, long]),
  ne: ('a' + 'b') == 'ac',
  cmp: [('a' + 'b') < 'ac', ('b' + 'b') < 'ac'],
  len: std.length('héllo' + '!'),
  char_at: ('ab' + 'cd')[2],
  as_key: { [k + '_new']: 1 },
  fields: std.objectFields({ ['f' + i]: i for i in [2, 1] }),
  set: std.set(['b' + 1, 'a' + 1, 'b' + 1, 'a1']),
  fmt: '%s-%s' % [k, 'k' + 2],
  get: std.get(o, 'k' + 9, 'default'),
}
