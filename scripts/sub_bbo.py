"""Subscribe to the bbo topic and to the depth/trade prefix; check they stay separate.
usage: python sub_bbo.py [tcp://127.0.0.1:5555] [seconds]"""
import sys, time, collections, zmq, msgpack
ep = sys.argv[1] if len(sys.argv) > 1 else "tcp://127.0.0.1:5555"
secs = float(sys.argv[2]) if len(sys.argv) > 2 else 15
ctx = zmq.Context()
bbo = ctx.socket(zmq.SUB); bbo.connect(ep); bbo.setsockopt(zmq.SUBSCRIBE, b"binance_spot_bbo:")
old = ctx.socket(zmq.SUB); old.connect(ep); old.setsockopt(zmq.SUBSCRIBE, b"binance_spot:")
poller = zmq.Poller(); poller.register(bbo, zmq.POLLIN); poller.register(old, zmq.POLLIN)
n = collections.Counter(); last = {}; bad_order = 0; leaked = 0; sample = None
end = time.time() + secs
while time.time() < end:
    for sock, _ in poller.poll(200):
        topic, payload = sock.recv_multipart()
        topic = topic.decode(); msg = msgpack.unpackb(payload, raw=False)
        if sock is bbo:
            n[topic] += 1; sample = sample or (topic, msg)
            if msg["sequence"] <= last.get(topic, 0): bad_order += 1
            last[topic] = msg["sequence"]
        else:
            n["(depth/trade prefix) " + topic] += 1
            if "best_bid" in msg and "bids" not in msg: leaked += 1
for t, c in sorted(n.items()): print(f"{t:55s} {c:6d} msgs  {c/secs:6.1f}/s")
print("sample:", sample)
print("bbo update ids strictly increasing:", bad_order == 0)
print("bbo frames leaked to 'binance_spot:' subscribers:", leaked)
