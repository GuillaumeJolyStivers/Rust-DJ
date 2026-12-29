"""Exporte un modèle de stylisation vers les fichiers attendus par dj-visual.

    style_{taille}_fp16.onnx   GPU : TensorRT, CUDA, DirectML, CoreML, MIGraphX
    style_{taille}_int8.onnx   NPU Snapdragon : QNN

Contrat : entrée et sortie [1, 3, N, N], f32, RVB entre 0 et 1, taille fixe.

Exemples :
    python export_model.py --out models --demo
    python export_model.py --out models --weights candy.pth --int8 --calibration captures/

`--weights` accepte les poids « fast neural style » de l'exemple officiel PyTorch
(TransformerNet). Vérifiez la licence des poids avant de les redistribuer.
"""

import argparse
import re
from pathlib import Path

import numpy as np
import onnx
import torch
from torch import nn


class ConvLayer(nn.Module):
    def __init__(self, i, o, k, stride):
        super().__init__()
        self.reflection_pad = nn.ReflectionPad2d(k // 2)
        self.conv2d = nn.Conv2d(i, o, k, stride)

    def forward(self, x):
        return self.conv2d(self.reflection_pad(x))


class Residual(nn.Module):
    def __init__(self, c):
        super().__init__()
        self.conv1, self.in1 = ConvLayer(c, c, 3, 1), nn.InstanceNorm2d(c, affine=True)
        self.conv2, self.in2 = ConvLayer(c, c, 3, 1), nn.InstanceNorm2d(c, affine=True)

    def forward(self, x):
        return x + self.in2(self.conv2(torch.relu(self.in1(self.conv1(x)))))


class Upsample(nn.Module):
    def __init__(self, i, o, k):
        super().__init__()
        self.reflection_pad = nn.ReflectionPad2d(k // 2)
        self.conv2d = nn.Conv2d(i, o, k)

    def forward(self, x):
        x = nn.functional.interpolate(x, scale_factor=2.0, mode="nearest")
        return self.conv2d(self.reflection_pad(x))


class TransformerNet(nn.Module):
    """Réseau de Johnson et al. (2016). Mêmes noms de poids que l'exemple PyTorch si width=32."""

    def __init__(self, width=32):
        super().__init__()
        a, b, c = width, width * 2, width * 4
        self.conv1, self.in1 = ConvLayer(3, a, 9, 1), nn.InstanceNorm2d(a, affine=True)
        self.conv2, self.in2 = ConvLayer(a, b, 3, 2), nn.InstanceNorm2d(b, affine=True)
        self.conv3, self.in3 = ConvLayer(b, c, 3, 2), nn.InstanceNorm2d(c, affine=True)
        for n in range(1, 6):
            setattr(self, f"res{n}", Residual(c))
        self.deconv1, self.in4 = Upsample(c, b, 3), nn.InstanceNorm2d(b, affine=True)
        self.deconv2, self.in5 = Upsample(b, a, 3), nn.InstanceNorm2d(a, affine=True)
        self.deconv3 = ConvLayer(a, 3, 9, 1)

    def forward(self, x):
        y = torch.relu(self.in1(self.conv1(x)))
        y = torch.relu(self.in2(self.conv2(y)))
        y = torch.relu(self.in3(self.conv3(y)))
        for n in range(1, 6):
            y = getattr(self, f"res{n}")(y)
        y = torch.relu(self.in4(self.deconv1(y)))
        y = torch.relu(self.in5(self.deconv2(y)))
        return self.deconv3(y)


class ZeroToOne(nn.Module):
    """Le réseau travaille entre 0 et 255 ; dj-visual entre 0 et 1."""

    def __init__(self, net):
        super().__init__()
        self.net = net

    def forward(self, image):
        return (self.net(image * 255.0) / 255.0).clamp(0.0, 1.0)


class Demo(nn.Module):
    """Même coût que le vrai réseau, mais poids aléatoires : sert à mesurer, pas à faire joli.

    L'image d'origine est mélangée à la sortie pour rester reconnaissable.
    """

    def __init__(self, net):
        super().__init__()
        self.net = net

    def forward(self, image):
        texture = torch.sigmoid(self.net(image * 2.0 - 1.0))
        return (image * 0.55 + texture * image.flip(1) * 0.9).clamp(0.0, 1.0)


def build(args):
    if args.demo:
        torch.manual_seed(7)
        return Demo(TransformerNet(args.width)).eval()
    state = torch.load(args.weights, map_location="cpu", weights_only=True)
    # Statistiques obsolètes, présentes dans les anciens fichiers de poids.
    state = {k: v for k, v in state.items() if not re.search(r"in\d+\.running_(mean|var)$", k)}
    net = TransformerNet(args.width)
    net.load_state_dict(state)
    return ZeroToOne(net).eval()


def to_fp16(src, dst):
    from onnxconverter_common import float16

    # Entrée et sortie restent en f32 : la conversion se fait sur le GPU.
    model = float16.convert_float_to_float16(onnx.load(src), keep_io_types=True)
    onnx.checker.check_model(model)
    onnx.save(model, dst)


def pictures(folder, size, count=64):
    """Images de calibration : captures du visuel si possible, sinon motifs synthétiques."""
    files = sorted(p for p in Path(folder).glob("*") if p.suffix.lower() in {".png", ".jpg", ".jpeg"}) if folder else []
    if files:
        from PIL import Image

        for f in files[:count]:
            im = Image.open(f).convert("RGB").resize((size, size))
            yield (np.asarray(im, np.float32) / 255.0).transpose(2, 0, 1)[None]
        return
    print("  calibration sur motifs synthétiques : préférez de vraies captures du visuel")
    rng = np.random.default_rng(3)
    y, x = np.mgrid[0:size, 0:size].astype(np.float32) / size
    for _ in range(count):
        f, p = rng.uniform(1, 14, (3, 2)), rng.uniform(0, 6.28, 3)
        im = [0.5 + 0.5 * np.sin(6.28 * (f[c, 0] * x + f[c, 1] * y) + p[c]) for c in range(3)]
        yield (np.stack(im) * rng.uniform(0.1, 1.0)).astype(np.float32)[None]


def to_int8(src, dst, folder, size, count):
    from onnxruntime.quantization import CalibrationDataReader, QuantType, quantize
    from onnxruntime.quantization.execution_providers.qnn import get_qnn_qdq_config, qnn_preprocess_model

    class Reader(CalibrationDataReader):
        def __init__(self):
            self.it = pictures(folder, size, count)

        def get_next(self):
            return next(({"image": im} for im in self.it), None)

    prepared = dst.with_suffix(".tmp.onnx")
    changed = qnn_preprocess_model(src, prepared)
    source = prepared if changed else src
    # Activations sur 16 bits : en 8 bits, les dégradés se découpent en bandes visibles.
    config = get_qnn_qdq_config(
        source, Reader(), activation_type=QuantType.QUInt16, weight_type=QuantType.QUInt8
    )
    quantize(source, dst, config)
    prepared.unlink(missing_ok=True)


def difference(reference, candidate, size):
    """Écart moyen avec le modèle d'origine, sur processeur, en niveaux sur 255."""
    import onnxruntime as ort

    image = next(pictures(None, size, 1))
    a, b = (
        ort.InferenceSession(str(p), providers=["CPUExecutionProvider"]).run(None, {"image": image})[0]
        for p in (reference, candidate)
    )
    return float(np.abs(a - b).mean() * 255)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--out", type=Path, required=True)
    source = p.add_mutually_exclusive_group(required=True)
    source.add_argument("--weights", type=Path)
    source.add_argument("--demo", action="store_true", help="poids aléatoires, pour tester la chaîne")
    p.add_argument("--sizes", type=int, nargs="+", default=[384, 512, 768])
    p.add_argument("--width", type=int, default=32, help="canaux de base ; 16 divise le calcul par 4")
    p.add_argument("--int8", action="store_true", help="produit aussi la version NPU")
    p.add_argument("--calibration", type=Path, help="dossier d'images pour --int8")
    p.add_argument("--calibration-count", type=int, default=64)
    args = p.parse_args()

    args.out.mkdir(parents=True, exist_ok=True)
    net = build(args)
    for size in args.sizes:
        if size % 64:
            p.error("la taille doit être un multiple de 64")
        base = args.out / f"style_{size}_fp32.onnx"
        torch.onnx.export(
            net, (torch.zeros(1, 3, size, size),), str(base),
            input_names=["image"], output_names=["styled"], opset_version=18, dynamo=False,
        )
        fp16 = args.out / f"style_{size}_fp16.onnx"
        to_fp16(base, fp16)
        print(f"{fp16.name} : {fp16.stat().st_size / 1e6:.1f} Mo, écart {difference(base, fp16, size):.2f}/255")
        if args.int8:
            int8 = args.out / f"style_{size}_int8.onnx"
            to_int8(base, int8, args.calibration, size, args.calibration_count)
            print(f"{int8.name} : {int8.stat().st_size / 1e6:.1f} Mo, écart {difference(base, int8, size):.2f}/255")
        base.unlink()


if __name__ == "__main__":
    main()
