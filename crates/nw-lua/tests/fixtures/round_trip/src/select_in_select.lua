local a, b, t = ...
local r = (a or 1) <= b and load(t[a or 1]) or nil
local s = a and (b and t or a) or (b or t)
print(r, s)
