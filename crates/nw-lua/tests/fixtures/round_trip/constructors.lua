local l0 = { 1, 2, x = f(), [y] = 3, g() }
local l1 = { { a = 1 }, {}, n = { h() } }
l0.k = function() end
l0[1], l1.n = {}, { (g()) }
return l0, l1, ...
