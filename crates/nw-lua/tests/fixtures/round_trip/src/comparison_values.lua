local a = x < y
local b = x == nil or not (y <= 3)
local c = (x and 1 or 2) .. (y and '' or 'z')
print(a, b, c)
