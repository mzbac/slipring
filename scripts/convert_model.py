"""Makes models/bgmv2.mlpackage. Only needed to change the model; needs torch, torchvision, coremltools.

    python3 scripts/convert_model.py <BackgroundMattingV2 checkout> <pytorch_mobilenetv2.pth>

From https://github.com/PeterL1n/BackgroundMattingV2 (MIT), release v1.0.0. Keeps only the base
network and its alpha output: the refiner's extra detail is lost on Slipring's grid anyway.
"""
import importlib.util
import sys

import coremltools as ct
import torch
from torch import nn
from torchvision.models.segmentation.deeplabv3 import ASPP

W, H = 512, 288  # must match src/matting.rs


def load(name):
    spec = importlib.util.spec_from_file_location(name, f"{sys.argv[1]}/model/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Net(nn.Module):
    def __init__(self):
        super().__init__()
        self.backbone = load("mobilenet").MobileNetV2Encoder(6)
        self.aspp = ASPP(320, [3, 6, 9])
        self.decoder = load("decoder").Decoder([256, 128, 64, 48, 37], [32, 24, 16, 6])

    def forward(self, src, bgr):
        x, *shortcuts = self.backbone(torch.cat([src, bgr], 1))
        return self.decoder(self.aspp(x), *shortcuts)[:, 0:1].clamp(0, 1) * 255


weights = torch.load(sys.argv[2], map_location="cpu", weights_only=True)
net = Net().eval()
net.load_state_dict({k: v for k, v in weights.items() if not k.startswith("refiner")})
last = net.decoder.conv4
net.decoder.conv4 = nn.Conv2d(last.in_channels, 1, 3, padding=1)
net.decoder.conv4.weight.data = last.weight.data[:1].clone()
net.decoder.conv4.bias.data = last.bias.data[:1].clone()

image = lambda name: ct.ImageType(name=name, shape=(1, 3, H, W), scale=1 / 255, color_layout=ct.colorlayout.RGB)
model = ct.convert(
    torch.jit.trace(net, (torch.rand(1, 3, H, W), torch.rand(1, 3, H, W))),
    inputs=[image("src"), image("bgr")],
    outputs=[ct.ImageType(name="pha", color_layout=ct.colorlayout.GRAYSCALE)],
    minimum_deployment_target=ct.target.macOS13,
    compute_precision=ct.precision.FLOAT16,
)
model.license = "MIT, Copyright (c) 2020 University of Washington"
model.short_description = "Background Matting V2, MobileNetV2 base network, alpha only"
model.save("models/bgmv2.mlpackage")
