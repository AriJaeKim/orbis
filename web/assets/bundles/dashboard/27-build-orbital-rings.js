    function buildOrbitalRings() {
      orbitalRings = [];
      const specs = [
        { key: "inner", radius: SHELL_META.inner.r3, r2: SHELL_META.inner.r2, tilt: RING_TILTS.inner, tube: 0.024, ticks: 24, speed: 0.42 },
        { key: "mid", radius: SHELL_META.mid.r3, r2: SHELL_META.mid.r2, tilt: RING_TILTS.mid, tube: 0.028, ticks: 36, speed: -0.32 },
        { key: "outer", radius: SHELL_META.outer.r3, r2: SHELL_META.outer.r2, tilt: RING_TILTS.outer, tube: 0.022, ticks: 48, speed: 0.22 },
        { key: "projects", radius: SHELL_META.projects.r3, r2: SHELL_META.projects.r2, tilt: RING_TILTS.projects, tube: 0.026, ticks: 56, speed: -0.18 }
      ];

      specs.forEach((spec) => {
        const baseRadius = spec.radius;
        const pivot = new THREE.Group();
        pivot.rotation.set(spec.tilt.rx, 0, spec.tilt.rz);

        const torusGeo = new THREE.TorusGeometry(spec.radius, spec.tube, 12, 128);
        torusGeo.rotateX(Math.PI * 0.5);
        const torusMat = new THREE.MeshBasicMaterial({
          color: 0x4da6ff,
          transparent: true,
          opacity: 0.24,
          depthWrite: false
        });
        const torusMesh = new THREE.Mesh(torusGeo, torusMat);
        pivot.add(torusMesh);

        const loopPts = [];
        const segs = 128;
        for (let i = 0; i < segs; i++) {
          const a = (i / segs) * Math.PI * 2;
          loopPts.push(new THREE.Vector3(Math.cos(a) * spec.radius, 0, Math.sin(a) * spec.radius));
        }
        const loopGeo = new THREE.BufferGeometry().setFromPoints(loopPts);
        const loopMat = new THREE.LineBasicMaterial({
          color: 0xffffff,
          transparent: true,
          opacity: 0.22,
          depthWrite: false
        });
        const loopLine = new THREE.LineLoop(loopGeo, loopMat);
        pivot.add(loopLine);

        const tickPts = [];
        for (let t = 0; t < spec.ticks; t++) {
          const a = (t / spec.ticks) * Math.PI * 2;
          const len = t % 4 === 0 ? 0.34 : 0.16;
          tickPts.push(
            new THREE.Vector3(Math.cos(a) * (spec.radius - len), 0, Math.sin(a) * (spec.radius - len)),
            new THREE.Vector3(Math.cos(a) * (spec.radius + len), 0, Math.sin(a) * (spec.radius + len))
          );
        }
        const tickGeo = new THREE.BufferGeometry().setFromPoints(tickPts);
        const tickMat = new THREE.LineBasicMaterial({
          color: 0xffffff,
          transparent: true,
          opacity: 0.16,
          depthWrite: false
        });
        const ticksMesh = new THREE.LineSegments(tickGeo, tickMat);
        pivot.add(ticksMesh);

        const sweepGeo = new THREE.TorusGeometry(spec.radius, spec.tube * 2.1, 10, 48, Math.PI * 0.42);
        sweepGeo.rotateX(Math.PI * 0.5);
        const sweepMat = new THREE.MeshBasicMaterial({
          color: 0xffb536,
          transparent: true,
          opacity: 0.0,
          blending: THREE.AdditiveBlending,
          depthWrite: false
        });
        const sweepMesh = new THREE.Mesh(sweepGeo, sweepMat);
        pivot.add(sweepMesh);

        scene.add(pivot);
        orbitalRings.push({ spec, baseRadius, pivot, torusMesh, torusMat, loopLine, loopMat, ticksMesh, tickMat, sweepMesh, sweepMat });
      });
    }

    function buildStarDust() {
      const count = 340;
      const positions = new Float32Array(count * 3);
      const colors = new Float32Array(count * 3);
      const cGold = new THREE.Color(0xffb536);
      const cCyan = new THREE.Color(0x4da6ff);
      const cMint = new THREE.Color(0x2fd396);
      const cWhite = new THREE.Color(0xdbe8ff);

      for (let i = 0; i < count; i++) {
        const angle = i * 2.3999632;
        const rad = 3.2 + ((i * 37.3) % 16.5);
        const spreadY = (((i * 71.7) % 100) / 100 - 0.5) * (rad * 0.85);
        positions[i * 3] = Math.cos(angle) * rad;
        positions[i * 3 + 1] = spreadY;
        positions[i * 3 + 2] = Math.sin(angle) * rad;

        const pick = i % 7 === 0 ? cGold : (i % 5 === 0 ? cCyan : (i % 9 === 0 ? cMint : cWhite));
        colors[i * 3] = pick.r;
        colors[i * 3 + 1] = pick.g;
        colors[i * 3 + 2] = pick.b;
      }

      const geo = new THREE.BufferGeometry();
      geo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
      geo.setAttribute("color", new THREE.BufferAttribute(colors, 3));

      const mat = new THREE.PointsMaterial({
        size: 0.42,
        map: dustTex,
        vertexColors: true,
        transparent: true,
        opacity: 0.22,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
        sizeAttenuation: true
      });

      starDustPoints = new THREE.Points(geo, mat);
      scene.add(starDustPoints);
    }

    function buildNodes3D() {
      hitMeshes = [];
      const coreGeoUnit = new THREE.SphereGeometry(1, 28, 22);
      const haloGeoUnit = new THREE.SphereGeometry(1, 24, 18);
      const pulseGeoUnit = new THREE.RingGeometry(1.38, 1.56, 40);
      pulseGeoUnit.rotateX(-Math.PI * 0.5);

      nodes.forEach((node) => {
        const baseR = SHELL_META[node.shell].size;
        const group = new THREE.Group();
        group.position.set(node.p3.x, node.p3.y, node.p3.z);

        const coreMat = new THREE.MeshStandardMaterial({
          color: 0xffffff,
          emissive: 0xffb536,
          emissiveIntensity: node.shell === "core" ? 1.35 : 0.72,
          roughness: 0.24,
          metalness: 0.18,
          transparent: true,
          opacity: 1.0
        });
        const coreMesh = new THREE.Mesh(coreGeoUnit, coreMat);
        coreMesh.scale.setScalar(baseR * 0.68);
        group.add(coreMesh);

        const haloMat = new THREE.MeshPhysicalMaterial({
          color: 0xffffff,
          emissive: 0x000000,
          transparent: true,
          opacity: node.shell === "core" ? 0.30 : 0.22,
          roughness: 0.12,
          metalness: 0.08,
          clearcoat: 1.0,
          clearcoatRoughness: 0.1,
          depthWrite: false
        });
        const haloMesh = new THREE.Mesh(haloGeoUnit, haloMat);
        haloMesh.scale.setScalar(baseR * 1.18);
        group.add(haloMesh);

        const spriteMat = new THREE.SpriteMaterial({
          map: glowTex,
          color: 0xffb536,
          transparent: true,
          opacity: node.shell === "core" ? 0.85 : 0.45,
          blending: THREE.AdditiveBlending,
          depthWrite: false
        });
        const glowSprite = new THREE.Sprite(spriteMat);
        glowSprite.scale.setScalar(baseR * (node.shell === "core" ? 4.8 : 3.2));
        group.add(glowSprite);

        const pulseMat = new THREE.MeshBasicMaterial({
          color: 0xffb536,
          side: THREE.DoubleSide,
          transparent: true,
          opacity: node.shell === "core" ? 0.55 : 0.0,
          blending: THREE.AdditiveBlending,
          depthWrite: false
        });
        const pulseRing = new THREE.Mesh(pulseGeoUnit, pulseMat);
        pulseRing.scale.setScalar(baseR);
        group.add(pulseRing);

        const hitGeo = new THREE.SphereGeometry(Math.max(0.75, baseR * 2.0), 12, 10);
        const hitMat = new THREE.MeshBasicMaterial({ visible: false });
        const hitMesh = new THREE.Mesh(hitGeo, hitMat);
        hitMesh.userData.nodeId = node.id;
        group.add(hitMesh);
        hitMeshes.push(hitMesh);

        scene.add(group);
        node.group = group;
        node.coreMesh = coreMesh;
        node.haloMesh = haloMesh;
        node.glowSprite = glowSprite;
        node.pulseRing = pulseRing;
        node.hitMesh = hitMesh;
      });
    }

    function buildSelectionReticle() {
      const grp = new THREE.Group();
      const rGeo = new THREE.TorusGeometry(1.55, 0.032, 8, 48);
      const rMat = new THREE.MeshBasicMaterial({
        color: 0xff7a1a,
        transparent: true,
        opacity: 0.92,
        depthWrite: false
      });
      const ring1 = new THREE.Mesh(rGeo, rMat);
      grp.add(ring1);

      const rGeo2 = new THREE.TorusGeometry(1.86, 0.02, 8, 48, Math.PI * 0.35);
      const rMat2 = new THREE.MeshBasicMaterial({
        color: 0xffb536,
        transparent: true,
        opacity: 0.85,
        depthWrite: false
      });
      const arcA = new THREE.Mesh(rGeo2, rMat2);
      const arcB = new THREE.Mesh(rGeo2, rMat2);
      arcB.rotation.z = Math.PI;
      grp.add(arcA, arcB);

      grp.userData = { ring1, rMat, rMat2 };
      scene.add(grp);
      selectionReticle = grp;
    }

    function computeBezierPoints(edge, mix) {
      const pA = new THREE.Vector3(edge.a.cur.x, edge.a.cur.y, edge.a.cur.z);
      const pB = new THREE.Vector3(edge.b.cur.x, edge.b.cur.y, edge.b.cur.z);
      const mid = new THREE.Vector3().addVectors(pA, pB).multiplyScalar(0.5);
      const dist = pA.distanceTo(pB);

      const archAmt = Math.min(2.8, dist * 0.20) * (0.12 + 0.88 * mix);
      const radial = mid.clone();
      if (radial.lengthSq() < 0.01) {
        radial.set(0, 1, 0);
      } else {
        radial.normalize();
      }
      const up = new THREE.Vector3(0, 1, 0);
      const lift = radial.multiplyScalar(archAmt * 0.45).addScaledVector(up, archAmt * 0.65 * edge.archSign * mix);
      mid.add(lift);

      edge.curve = new THREE.QuadraticBezierCurve3(pA, mid, pB);
      return edge.curve.getPoints(26);
    }

    function buildEdges3D() {
      const MAX_PACKETS_PER_EDGE = 3;
      const TRAIL_DOTS_PER_PACKET = 4;
      const packetGeo = new THREE.SphereGeometry(0.088, 8, 8);
      const arrowGeo = new THREE.ConeGeometry(0.115, 0.32, 5);
      const arrowUp = new THREE.Vector3(0, 1, 0);

      edges.forEach((edge) => {
        const pts = computeBezierPoints(edge, oState.modeMix);

        const solidGeo = new THREE.BufferGeometry().setFromPoints(pts);
        const solidMat = new THREE.LineBasicMaterial({
          color: 0x8ea0be,
          transparent: true,
          opacity: 0.24,
          depthWrite: false
        });
        const solidLine = new THREE.Line(solidGeo, solidMat);
        scene.add(solidLine);

        const dashedGeo = new THREE.BufferGeometry().setFromPoints(pts);
        const dashedMat = new THREE.LineDashedMaterial({
          color: 0x757e8f,
          dashSize: 0.42,
          gapSize: 0.34,
          transparent: true,
          opacity: 0.72,
          depthWrite: false
        });
        const dashedLine = new THREE.Line(dashedGeo, dashedMat);
        dashedLine.computeLineDistances();
        dashedLine.visible = false;
        scene.add(dashedLine);

        // Mid-edge subtle directional arrowhead pointing source -> destination
        const arrowMat = new THREE.MeshBasicMaterial({
          color: 0x8ea0be,
          transparent: true,
          opacity: 0.72,
          depthWrite: false
        });
        const arrowMesh = new THREE.Mesh(arrowGeo, arrowMat);
        const arrowMeshRev = new THREE.Mesh(arrowGeo, arrowMat);
        if (edge.curve) {
          arrowMesh.position.copy(edge.curve.getPoint(0.58));
          const tan = edge.curve.getTangent(0.58).normalize();
          arrowMesh.quaternion.setFromUnitVectors(arrowUp, tan);
          arrowMeshRev.position.copy(edge.curve.getPoint(0.42));
          const tanRev = edge.curve.getTangent(0.42).normalize().negate();
          arrowMeshRev.quaternion.setFromUnitVectors(arrowUp, tanRev);
        }
        arrowMesh.visible = false;
        arrowMeshRev.visible = false;
        scene.add(arrowMesh, arrowMeshRev);

        edge.solidLine = solidLine;
        edge.dashedLine = dashedLine;
        edge.arrowMesh = arrowMesh;
        edge.arrowMeshRev = arrowMeshRev;
        edge.arrowMat = arrowMat;

        edge.packets = [];
        for (let k = 0; k < MAX_PACKETS_PER_EDGE; k++) {
          const coreMat = new THREE.MeshBasicMaterial({
            color: 0xffffff,
            transparent: true,
            opacity: 0.96
          });
          const core = new THREE.Mesh(packetGeo, coreMat);

          const haloMat = new THREE.SpriteMaterial({
            map: packetTex,
            color: 0x4da6ff,
            transparent: true,
            opacity: 0.85,
            blending: THREE.AdditiveBlending,
            depthWrite: false
          });
          const halo = new THREE.Sprite(haloMat);
          halo.scale.setScalar(0.55);

          core.visible = false;
          halo.visible = false;
          scene.add(core, halo);

          const trails = [];
          for (let ti = 0; ti < TRAIL_DOTS_PER_PACKET; ti++) {
            const tMat = new THREE.SpriteMaterial({
              map: packetTex,
              color: 0x4da6ff,
              transparent: true,
              opacity: 0.45,
              blending: THREE.AdditiveBlending,
              depthWrite: false
            });
            const tSprite = new THREE.Sprite(tMat);
            tSprite.scale.setScalar(0.36 - ti * 0.06);
            tSprite.visible = false;
            scene.add(tSprite);
            trails.push({ sprite: tSprite, mat: tMat });
          }

          edge.packets.push({ core, coreMat, halo, haloMat, trails });
        }
      });
    }

    function updateEdgeCurvesGeometry() {
      const arrowUp = new THREE.Vector3(0, 1, 0);
      for (let i = 0; i < edges.length; i++) {
        const edge = edges[i];
        const pts = computeBezierPoints(edge, oState.modeMix);
        edge.solidLine.geometry.setFromPoints(pts);
        edge.dashedLine.geometry.setFromPoints(pts);
        if (edge.dashedLine.visible) {
          edge.dashedLine.computeLineDistances();
        }
        if (edge.arrowMesh && edge.curve) {
          edge.arrowMesh.position.copy(edge.curve.getPoint(0.58));
          const tan = edge.curve.getTangent(0.58).normalize();
          edge.arrowMesh.quaternion.setFromUnitVectors(arrowUp, tan);
          if (edge.arrowMeshRev) {
            edge.arrowMeshRev.position.copy(edge.curve.getPoint(0.42));
            const tanRev = edge.curve.getTangent(0.42).normalize().negate();
            edge.arrowMeshRev.quaternion.setFromUnitVectors(arrowUp, tanRev);
          }
        }
      }
    }

    function buildHtmlLabels() {
      dom.labelLayer.innerHTML = "";
      nodes.forEach((node) => {
        const el = document.createElement("div");
        el.className = "orb-node-label" + (node.shell === "core" ? " is-core" : "");
        el.style.opacity = "0";

        const dot = document.createElement("span");
        dot.className = "orb-nl-dot";
        const txt = document.createElement("span");
        txt.textContent = node.label;

        el.appendChild(dot);
        el.appendChild(txt);
        dom.labelLayer.appendChild(el);

        node.labelEl = el;
        node.labelDotEl = dot;
        node.labelTextEl = txt;
      });
    }

