local v = f()
if v then v = v and a and b end
while v do
  local t = {}
  t = v and (a and v or t)
  v = t
end
