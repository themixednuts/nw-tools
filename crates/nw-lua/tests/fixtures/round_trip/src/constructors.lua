local t = { 1, 2, x = f(), [y] = 3, g() }
local u = { { a = 1 }, {}, n = { h() } }
t.k = function() end
t[1], u.n = {}, { (g()) }
return t, u, ...
