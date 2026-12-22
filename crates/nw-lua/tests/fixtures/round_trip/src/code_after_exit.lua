local function f(n)
  while true do if n then break end n = g() end
  do return n end
  h(n)
end
for i = 1, 3 do do break end print(i) end
f(1)
