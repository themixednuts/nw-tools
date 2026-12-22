-- A call changes a local that was copied before it.
local x = 1
local function change() x = 100 return 1 end
local sum = x
sum = sum + change()
local list = { 5, 6 }
local function replace() list = { 9 } return 2 end
local item = list
item = item[replace()]
print(sum, item)
do
  local v, t = {}, {}
  v.f, t.g, v = change(), 2, 3
  print(v, t.g)
end
