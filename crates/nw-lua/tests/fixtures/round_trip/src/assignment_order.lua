local v, w = {}, {}
v.f, v = w, {}
v[w], w = w, v
w = f() + w
w = w - f()
v, w = w, v
print(v, w)
