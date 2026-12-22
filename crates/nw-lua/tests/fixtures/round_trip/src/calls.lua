local o = f(g(...))
o:m(o.n(), ...);
(o or f):m('x')
local a, b = o:k()
return o.z(a, (b()))
