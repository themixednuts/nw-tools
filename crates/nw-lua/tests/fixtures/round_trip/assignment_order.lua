local l0 = {}
local l1 = {}
l0.f, l0 = l1, {}
l0[l1], l1 = l1, l0
l1 = f() + l1
l1 = l1 - f()
l0, l1 = l1, l0
print(l0, l1)
