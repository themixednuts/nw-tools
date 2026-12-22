repeat
  local a = f()
  if a then break end
  g(a)
until true
h()
