# Attrappe: v0.4.2 importiert zeroconf (mDNS-Ankündigung, server/mdns.py); das Orakel-Image hat das Paket nicht (kein Netz im Bau),
# der Planer nutzt es nicht. Nur damit der Server-Import gelingt.
import enum
class InterfaceChoice(enum.Enum):
    All = 1
    Default = 2
class IPVersion(enum.Enum):
    V4Only = 1
    V6Only = 2
    All = 3
