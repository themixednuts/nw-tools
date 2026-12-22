local l0 = 1
local function l1()
	l0 = 100
	return 1
end
local l2 = l0
l2 = l2 + l1()
local l3 = { 5, 6 }
local function l4()
	l3 = { 9 }
	return 2
end
local l5 = l3
l5 = l5[l4()]
print(l2, l5)
local l6 = {}
local l7 = {}
local l8 = l6
local l9 = l1()
l7.g, l6 = 2, 3
l8.f = l9
print(l6, l7.g)
