local n = 0
repeat
  n = n + 1
  if n > 3 then break end
  local done = check(n)
until done or n == 2
print(n)
