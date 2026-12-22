local l0, l1, l2 = ...
local l3 = (l0 or 1) <= l1 and load(l2[l0 or 1]) or nil
local l4 = l0 and (l1 and l2 or l0) or l1 or l2
print(l3, l4)
