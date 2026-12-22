local l0 = x < y
local l1 = x == nil or not (y <= 3)
local l2 = (x and 1 or 2) .. (y and "" or "z")
print(l0, l1, l2)
